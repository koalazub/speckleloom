use crate::ui_design;
#[cfg(test)]
use native_acquisition::CameraAmbiguityResolutionError;
use native_acquisition::{
    CameraConnection, CameraIdentity as CoreCameraIdentity, CameraModelId as CoreCameraModelId,
    CameraOpenErrorKind as CoreCameraOpenErrorKind, CameraOpenFailure, CameraProbeOutcome,
    CameraReconcileAction, CameraReconcileTrigger, CameraReconciler,
    CameraSelector as CoreCameraSelector, CameraSerial as CoreCameraSerial,
    CameraUsbSpeed as CoreCameraUsbSpeed, EnumeratedCamera as CoreEnumeratedCamera, MonoTime,
    ReconcileGeneration,
};
use native_camera::{
    CameraCatalog, CameraDiscoveryError, CameraIdentity, CameraSerial, CameraUsbSpeed,
    DiscoveredCamera,
};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CameraDiscoveryOrigin {
    Startup,
    Manual,
    UsbEvent,
}

impl CameraDiscoveryOrigin {
    fn is_manual(self) -> bool {
        matches!(self, Self::Manual)
    }

    fn reconcile_trigger(self) -> CameraReconcileTrigger {
        match self {
            Self::Startup => CameraReconcileTrigger::Startup,
            Self::Manual => CameraReconcileTrigger::ManualReconnectAll,
            Self::UsbEvent => CameraReconcileTrigger::HotplugAttach,
        }
    }
}

const AUTO_CONNECT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

fn core_serial(serial: &CameraSerial) -> CoreCameraSerial {
    match serial {
        CameraSerial::Known(serial) => CoreCameraSerial::Known(serial.clone()),
        CameraSerial::Unavailable => CoreCameraSerial::Unavailable,
    }
}

fn core_speed(speed: CameraUsbSpeed) -> CoreCameraUsbSpeed {
    match speed {
        CameraUsbSpeed::Unknown => CoreCameraUsbSpeed::Unknown,
        CameraUsbSpeed::Low => CoreCameraUsbSpeed::Low,
        CameraUsbSpeed::Full => CoreCameraUsbSpeed::Full,
        CameraUsbSpeed::High => CoreCameraUsbSpeed::High,
        CameraUsbSpeed::Super => CoreCameraUsbSpeed::Super,
        CameraUsbSpeed::SuperPlus => CoreCameraUsbSpeed::SuperPlus,
    }
}

fn core_selector_from_serial(
    serial: &CameraSerial,
    bus_number: u8,
    address: u8,
) -> CoreCameraSelector {
    match serial {
        CameraSerial::Known(serial) => CoreCameraSelector::Serial(serial.clone()),
        CameraSerial::Unavailable => CoreCameraSelector::UsbLocation {
            bus_number,
            address,
        },
    }
}

fn core_selector(identity: &CameraIdentity) -> CoreCameraSelector {
    match &identity.selector {
        native_camera::CameraSelector::Serial(serial) => CoreCameraSelector::Serial(serial.clone()),
        native_camera::CameraSelector::UsbLocation {
            bus_number,
            address,
        } => CoreCameraSelector::UsbLocation {
            bus_number: *bus_number,
            address: *address,
        },
    }
}

fn core_camera_selector(camera: &DiscoveredCamera) -> CoreCameraSelector {
    core_selector_from_serial(&camera.serial, camera.bus_number, camera.address)
}

fn core_identity_from_identity(identity: &CameraIdentity) -> CoreCameraIdentity {
    CoreCameraIdentity {
        provider: identity.provider.as_str().to_owned(),
        model: CoreCameraModelId::new("prophesee_evk4"),
        selector: core_selector(identity),
    }
}

#[cfg(test)]
fn core_identity_from_camera(camera: &DiscoveredCamera) -> CoreCameraIdentity {
    CoreCameraIdentity {
        provider: camera.provider.as_str().to_owned(),
        model: CoreCameraModelId::new("prophesee_evk4"),
        selector: core_camera_selector(camera),
    }
}

fn core_enumerated_camera(camera: &DiscoveredCamera) -> CoreEnumeratedCamera {
    CoreEnumeratedCamera {
        model: CoreCameraModelId::new("prophesee_evk4"),
        display_name: camera.display_name.clone(),
        serial: core_serial(&camera.serial),
        bus_number: camera.bus_number,
        address: camera.address,
        speed: core_speed(camera.speed),
    }
}

fn core_discovery_error(error: &CameraDiscoveryError) -> native_acquisition::CameraDiscoveryError {
    match error {
        CameraDiscoveryError::Usb(message) => {
            native_acquisition::CameraDiscoveryError::Usb(message.clone())
        }
        CameraDiscoveryError::DuplicateIdentity(identity) => {
            native_acquisition::CameraDiscoveryError::DuplicateIdentity(
                core_identity_from_identity(identity),
            )
        }
    }
}

fn matching_camera(
    cameras: &[&DiscoveredCamera],
    identity: &CoreCameraIdentity,
) -> Option<DiscoveredCamera> {
    for &camera in cameras {
        if core_camera_selector(camera) == identity.selector {
            return Some(camera.clone());
        }
    }
    None
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CameraDiscoveryState {
    #[default]
    Unknown,
    Searching,
    Detected(Vec<DiscoveredCamera>),
    NotFound,
    Failed(String),
}

impl CameraDiscoveryState {
    pub fn hardware_state(&self) -> ui_design::CameraHardwareState {
        match self {
            Self::Unknown => ui_design::CameraHardwareState::Unknown,
            Self::Searching => ui_design::CameraHardwareState::Searching,
            Self::Detected(cameras) if self.supported_count() > 0 => {
                ui_design::CameraHardwareState::Detected
            }
            Self::Detected(_) => ui_design::CameraHardwareState::Unsupported,
            Self::NotFound => ui_design::CameraHardwareState::NotFound,
            Self::Failed(_) => ui_design::CameraHardwareState::Failed,
        }
    }

    pub fn is_searching(&self) -> bool {
        matches!(self, Self::Searching)
    }

    pub fn detected_cameras(&self) -> &[DiscoveredCamera] {
        match self {
            Self::Detected(cameras) => cameras,
            Self::Unknown | Self::Searching | Self::NotFound | Self::Failed(_) => &[],
        }
    }

    pub fn supported_cameras(&self) -> Vec<&DiscoveredCamera> {
        self.detected_cameras()
            .iter()
            .filter(|camera| camera.is_supported())
            .collect()
    }

    pub fn supported_count(&self) -> usize {
        self.detected_cameras()
            .iter()
            .filter(|camera| camera.is_supported())
            .count()
    }

    pub fn unsupported_count(&self) -> usize {
        self.detected_cameras()
            .iter()
            .filter(|camera| !camera.is_supported())
            .count()
    }

    pub fn hardware_label(&self) -> String {
        match self {
            Self::Detected(cameras) => {
                let supported = self.supported_cameras();
                match supported.as_slice() {
                    [camera] => format!("● {} detected", camera.display_name),
                    [] => cameras.first().map_or_else(
                        || {
                            ui_design::CameraHardwareState::Unsupported
                                .label()
                                .to_owned()
                        },
                        |camera| format!("○ {} is not supported", camera.display_name),
                    ),
                    supported => format!("● {} supported cameras detected", supported.len()),
                }
            }
            Self::Unknown | Self::Searching | Self::NotFound | Self::Failed(_) => {
                self.hardware_state().label().to_owned()
            }
        }
    }

    pub fn hardware_detail(&self) -> String {
        match self {
            Self::Unknown => "Choose Connect Camera to check the USB connection.".into(),
            Self::Searching => "Looking for connected event cameras over USB.".into(),
            Self::Detected(cameras) => {
                let supported = self.supported_cameras();
                let mut details = if supported.is_empty() {
                    match cameras.first().map(camera_identity_detail) {
                        Some(detail) => detail,
                        None => String::new(),
                    }
                } else {
                    supported
                        .iter()
                        .map(|camera| camera_identity_detail(camera))
                        .collect::<Vec<_>>()
                        .join(" · ")
                };
                if supported.is_empty() {
                    details.push_str(
                        " No camera adapter is available for this model. Use a supported camera or update Prophesee Capture.",
                    );
                } else if self.unsupported_count() > 0 {
                    details.push_str(" Other connected USB devices are not supported cameras.");
                }
                details
            }
            Self::NotFound => {
                "Connect a supported event camera over USB and turn it on, then choose Connect Camera."
                    .into()
            }
            Self::Failed(error) => format!(
                "Couldn't list USB devices: {error}. Check the camera cable and power, then choose Connect Camera."
            ),
        }
    }
}

fn camera_identity_detail(camera: &DiscoveredCamera) -> String {
    match &camera.serial {
        CameraSerial::Known(serial) => {
            format!("{} · serial {serial}", camera.display_name)
        }
        CameraSerial::Unavailable => format!(
            "{} · USB bus {} address {}",
            camera.display_name, camera.bus_number, camera.address
        ),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraBusyReason {
    Closing,
    Recording,
    ReplayActive,
    Session,
    ReplayLoaded,
}

impl CameraBusyReason {
    pub fn auto_description(self) -> &'static str {
        match self {
            Self::Closing => "Wait for Prophesee Capture to finish closing.",
            Self::Recording => "Stop the recording to connect the camera.",
            Self::ReplayActive => "Stop the replay to connect the camera.",
            Self::Session => "Stop the current preview to connect the camera.",
            Self::ReplayLoaded => "A replay recording is open. Choose Connect Camera to switch.",
        }
    }

    pub fn manual_description(self) -> &'static str {
        match self {
            Self::Closing => "The app is closing.",
            Self::Recording => "Stop the recording before connecting a camera.",
            Self::ReplayActive => "Stop the replay before connecting a camera.",
            Self::Session => "Stop the current preview before connecting a camera.",
            Self::ReplayLoaded => "Close the replay recording before connecting a camera.",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraConnectScope {
    Manual,
    Auto,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppLifecycleActivity {
    Running,
    Closing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingActivity {
    Inactive,
    Active,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayActivity {
    Inactive,
    Active,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewActivity {
    Inactive,
    Active,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplaySelection {
    Empty,
    Loaded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CameraActivity {
    pub lifecycle: AppLifecycleActivity,
    pub recording: RecordingActivity,
    pub replay: ReplayActivity,
    pub preview: PreviewActivity,
    pub replay_selection: ReplaySelection,
}

impl Default for CameraActivity {
    fn default() -> Self {
        Self {
            lifecycle: AppLifecycleActivity::Running,
            recording: RecordingActivity::Inactive,
            replay: ReplayActivity::Inactive,
            preview: PreviewActivity::Inactive,
            replay_selection: ReplaySelection::Empty,
        }
    }
}

impl CameraActivity {
    pub fn from_boundary_flags(
        closing: bool,
        recording_active: bool,
        replay_active: bool,
        preview_session: bool,
        replay_loaded: bool,
    ) -> Self {
        Self {
            lifecycle: if closing {
                AppLifecycleActivity::Closing
            } else {
                AppLifecycleActivity::Running
            },
            recording: if recording_active {
                RecordingActivity::Active
            } else {
                RecordingActivity::Inactive
            },
            replay: if replay_active {
                ReplayActivity::Active
            } else {
                ReplayActivity::Inactive
            },
            preview: if preview_session {
                PreviewActivity::Active
            } else {
                PreviewActivity::Inactive
            },
            replay_selection: if replay_loaded {
                ReplaySelection::Loaded
            } else {
                ReplaySelection::Empty
            },
        }
    }

    pub fn availability(self) -> CameraAvailability {
        match self.lifecycle {
            AppLifecycleActivity::Closing => CameraAvailability::Closing,
            AppLifecycleActivity::Running => match self.recording {
                RecordingActivity::Active => CameraAvailability::Recording,
                RecordingActivity::Inactive => match self.replay {
                    ReplayActivity::Active => CameraAvailability::ReplayActive,
                    ReplayActivity::Inactive => match self.preview {
                        PreviewActivity::Active => CameraAvailability::PreviewSession,
                        PreviewActivity::Inactive => match self.replay_selection {
                            ReplaySelection::Loaded => CameraAvailability::ReplayLoaded,
                            ReplaySelection::Empty => CameraAvailability::Available,
                        },
                    },
                },
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CameraAvailability {
    Closing,
    Recording,
    ReplayActive,
    PreviewSession,
    ReplayLoaded,
    #[default]
    Available,
}

impl CameraAvailability {
    pub fn resolve(
        closing: bool,
        recording_active: bool,
        replay_active: bool,
        preview_session: bool,
        replay_loaded: bool,
    ) -> Self {
        CameraActivity::from_boundary_flags(
            closing,
            recording_active,
            replay_active,
            preview_session,
            replay_loaded,
        )
        .availability()
    }

    pub fn busy_reason(self, scope: CameraConnectScope) -> Option<CameraBusyReason> {
        match self {
            Self::Closing => Some(CameraBusyReason::Closing),
            Self::Recording => Some(CameraBusyReason::Recording),
            Self::ReplayActive => Some(CameraBusyReason::ReplayActive),
            Self::PreviewSession => Some(CameraBusyReason::Session),
            Self::ReplayLoaded => match scope {
                CameraConnectScope::Manual => None,
                CameraConnectScope::Auto => Some(CameraBusyReason::ReplayLoaded),
            },
            Self::Available => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManualConnectDecision {
    Connect(DiscoveredCamera),
    NoCamera,
    Unsupported(DiscoveredCamera),
    Multiple { supported_count: usize },
    Busy(CameraBusyReason),
    NotReady,
}

impl ManualConnectDecision {
    pub fn status_message(&self) -> Option<String> {
        match self {
            Self::Connect(_) => None,
            Self::NoCamera => Some(
                "No supported event camera was found. Check the USB cable and camera power, then choose Connect Camera."
                    .into(),
            ),
            Self::Unsupported(camera) => Some(format!(
                "{} is connected, but Prophesee Capture has no camera adapter for it. Use a supported camera or update the app.",
                camera.display_name
            )),
            Self::Multiple { supported_count } => Some(format!(
                "{supported_count} supported cameras are connected. Disconnect all but one, then choose Connect Camera."
            )),
            Self::Busy(reason) => Some(reason.manual_description().into()),
            Self::NotReady => Some("Camera detection is still running. Wait for it to finish.".into()),
        }
    }
}

pub fn manual_connect_decision(
    state: &CameraDiscoveryState,
    availability: CameraAvailability,
) -> ManualConnectDecision {
    if let Some(reason) = availability.busy_reason(CameraConnectScope::Manual) {
        return ManualConnectDecision::Busy(reason);
    }
    let supported = state.supported_cameras();
    match supported.as_slice() {
        [] if matches!(
            state,
            CameraDiscoveryState::Unknown | CameraDiscoveryState::Searching
        ) =>
        {
            ManualConnectDecision::NotReady
        }
        [] => match state
            .detected_cameras()
            .iter()
            .find(|camera| !camera.is_supported())
        {
            Some(camera) => ManualConnectDecision::Unsupported(camera.clone()),
            None => ManualConnectDecision::NoCamera,
        },
        [camera] => ManualConnectDecision::Connect((*camera).clone()),
        cameras => ManualConnectDecision::Multiple {
            supported_count: cameras.len(),
        },
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraAttachNotice {
    pub camera: DiscoveredCamera,
    pub reason: CameraBusyReason,
}

impl CameraAttachNotice {
    pub fn label(&self) -> &'static str {
        "Camera detected"
    }

    pub fn description(&self) -> String {
        format!(
            "{} is connected. {}",
            self.camera.display_name,
            self.reason.auto_description()
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutoConnectDecision {
    Connect(DiscoveredCamera),
    Prompt(CameraAttachNotice),
    Multiple { supported_count: usize },
    Idle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoConnectFailureClass {
    Transient,
    Permanent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScheduledAutoConnectWake {
    token: u64,
    generation: u64,
    deadline: Instant,
}

pub trait CameraDiscoverySource: Send + Sync + 'static {
    fn discover(&self) -> Result<Vec<DiscoveredCamera>, CameraDiscoveryError>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CameraCatalogSource;

impl CameraDiscoverySource for CameraCatalogSource {
    fn discover(&self) -> Result<Vec<DiscoveredCamera>, CameraDiscoveryError> {
        CameraCatalog::builtin().discover()
    }
}

enum DiscoveryLifecycle {
    Idle,
    Searching {
        generation: u64,
    },
    Cancelled {
        last_generation: u64,
    },
    Finished {
        state: CameraDiscoveryState,
        last_generation: u64,
    },
}

impl DiscoveryLifecycle {
    fn last_generation(&self) -> u64 {
        match self {
            Self::Idle => 0,
            Self::Searching { generation } => *generation,
            Self::Cancelled { last_generation }
            | Self::Finished {
                last_generation, ..
            } => *last_generation,
        }
    }
}

pub struct CameraDiscovery {
    source: Arc<dyn CameraDiscoverySource>,
    lifecycle: DiscoveryLifecycle,
    state_revision: u64,
    reconciler: CameraReconciler,
    epoch: Instant,
    prompt: Option<CameraAttachNotice>,
    scheduled_wake: Option<ScheduledAutoConnectWake>,
    next_wake_token: u64,
    opening_announced: Option<u64>,
    opening_deadline: Option<Instant>,
    reserved_core_probe: Option<ReconcileGeneration>,
    probe_in_flight: bool,
    running_probe_origin: Option<CameraDiscoveryOrigin>,
    pending_probe: Option<(u64, CameraDiscoveryOrigin)>,
}

static UNKNOWN_DISCOVERY_STATE: CameraDiscoveryState = CameraDiscoveryState::Unknown;
static SEARCHING_DISCOVERY_STATE: CameraDiscoveryState = CameraDiscoveryState::Searching;

impl CameraDiscovery {
    pub fn catalog() -> Self {
        Self::new(Arc::new(CameraCatalogSource))
    }

    pub fn new(source: Arc<dyn CameraDiscoverySource>) -> Self {
        Self {
            source,
            lifecycle: DiscoveryLifecycle::Idle,
            state_revision: 0,
            reconciler: CameraReconciler::new(),
            epoch: Instant::now(),
            prompt: None,
            scheduled_wake: None,
            next_wake_token: 0,
            opening_announced: None,
            opening_deadline: None,
            reserved_core_probe: None,
            probe_in_flight: false,
            running_probe_origin: None,
            pending_probe: None,
        }
    }

    pub fn source(&self) -> Arc<dyn CameraDiscoverySource> {
        self.source.clone()
    }

    pub fn state_revision(&self) -> u64 {
        self.state_revision
    }

    pub fn state(&self) -> &CameraDiscoveryState {
        match &self.lifecycle {
            DiscoveryLifecycle::Idle | DiscoveryLifecycle::Cancelled { .. } => {
                &UNKNOWN_DISCOVERY_STATE
            }
            DiscoveryLifecycle::Searching { .. } => &SEARCHING_DISCOVERY_STATE,
            DiscoveryLifecycle::Finished { state, .. } => state,
        }
    }

    #[cfg(test)]
    pub fn reconciliation_connection(&self) -> &CameraConnection {
        self.reconciler.connection()
    }

    #[cfg(test)]
    pub fn ambiguous_candidates(&self) -> Option<(ReconcileGeneration, Vec<CoreCameraIdentity>)> {
        match self.reconciler.connection() {
            CameraConnection::Ambiguous {
                generation,
                candidates,
            } => Some((*generation, candidates.clone())),
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn resolve_camera_ambiguity(
        &mut self,
        generation: ReconcileGeneration,
        identity: CoreCameraIdentity,
        now: Instant,
    ) -> Result<CameraReconcileAction, CameraAmbiguityResolutionError> {
        let mono = self.mono_time(now);
        let action = self
            .reconciler
            .resolve_ambiguity(generation, identity, mono)?;
        self.apply_reconcile_action(&action);
        Ok(action)
    }

    pub fn begin_search(&mut self) -> u64 {
        self.state_revision = self.state_revision.wrapping_add(1);
        let Some(generation) = self.lifecycle.last_generation().checked_add(1) else {
            self.lifecycle = DiscoveryLifecycle::Cancelled {
                last_generation: u64::MAX,
            };
            return u64::MAX;
        };
        self.lifecycle = DiscoveryLifecycle::Searching { generation };
        generation
    }

    fn coalesced_probe_origin(&self, incoming: CameraDiscoveryOrigin) -> CameraDiscoveryOrigin {
        if incoming.is_manual() {
            return incoming;
        }
        if self
            .pending_probe
            .as_ref()
            .is_some_and(|(_, origin)| origin.is_manual())
            || (self.pending_probe.is_none()
                && self
                    .running_probe_origin
                    .is_some_and(CameraDiscoveryOrigin::is_manual))
        {
            return CameraDiscoveryOrigin::Manual;
        }
        incoming
    }

    fn mono_time(&self, now: Instant) -> MonoTime {
        let nanos = now.saturating_duration_since(self.epoch).as_nanos();
        let nanos = match u64::try_from(nanos) {
            Ok(nanos) => nanos,
            Err(_) => u64::MAX,
        };
        MonoTime::from_nanoseconds(nanos)
    }

    fn instant_from_mono(&self, time: MonoTime) -> Instant {
        match self
            .epoch
            .checked_add(Duration::from_nanos(time.nanoseconds()))
        {
            Some(instant) => instant,
            None => self.epoch,
        }
    }

    fn apply_reconcile_action(&mut self, action: &CameraReconcileAction) {
        match action {
            CameraReconcileAction::Noop => {}
            CameraReconcileAction::Open { .. } => {
                self.opening_announced = None;
                self.opening_deadline = None;
                self.prompt = None;
            }
            CameraReconcileAction::Enumerate { .. }
            | CameraReconcileAction::CloseCurrent { .. }
            | CameraReconcileAction::RetryScheduled { .. }
            | CameraReconcileAction::FailClosed { .. }
            | CameraReconcileAction::ResolveAmbiguity { .. } => {
                self.opening_announced = None;
                self.opening_deadline = None;
                self.prompt = None;
                self.scheduled_wake = None;
            }
        }
    }

    fn reset_reconciler_core(&mut self) {
        self.reconciler.set_enabled(false);
        self.reconciler.set_enabled(true);
        self.opening_announced = None;
        self.opening_deadline = None;
        self.prompt = None;
        self.scheduled_wake = None;
        self.reserved_core_probe = None;
    }

    fn fail_open_attempt(
        &mut self,
        identity: CoreCameraIdentity,
        failure_class: AutoConnectFailureClass,
        now: Instant,
    ) -> bool {
        let mono = self.mono_time(now);
        let action = self
            .reconciler
            .trigger(CameraReconcileTrigger::Startup, mono);
        self.apply_reconcile_action(&action);
        let Some(generation) = self.reconciler.pending_probe() else {
            return false;
        };
        let (kind, message) = match failure_class {
            AutoConnectFailureClass::Transient => (
                CoreCameraOpenErrorKind::Busy,
                "camera connection attempt failed",
            ),
            AutoConnectFailureClass::Permanent => (
                CoreCameraOpenErrorKind::Unavailable,
                "camera connection failed permanently",
            ),
        };
        let action = self.reconciler.complete_probe(
            generation,
            CameraProbeOutcome::OpenFailed {
                identity,
                failure: CameraOpenFailure::new(kind, message),
            },
            mono,
            "prophesee",
        );
        self.apply_reconcile_action(&action);
        true
    }

    fn open_single_camera_in_core(&mut self, camera: &DiscoveredCamera, now: Instant) -> bool {
        self.reset_reconciler_core();
        let mono = self.mono_time(now);
        let action = self
            .reconciler
            .trigger(CameraReconcileTrigger::ManualReconnectAll, mono);
        self.apply_reconcile_action(&action);
        let Some(generation) = self.reconciler.pending_probe() else {
            return false;
        };
        let provider = camera.provider.as_str().to_owned();
        let action = self.reconciler.complete_probe(
            generation,
            CameraProbeOutcome::Enumerated(vec![core_enumerated_camera(camera)]),
            mono,
            &provider,
        );
        self.apply_reconcile_action(&action);
        matches!(
            self.reconciler.connection(),
            CameraConnection::Opening { .. }
        )
    }

    fn ensure_ambiguity_in_core(&mut self, cameras: &[&DiscoveredCamera], now: Instant) {
        self.reset_reconciler_core();
        let mono = self.mono_time(now);
        let action = self
            .reconciler
            .trigger(CameraReconcileTrigger::ManualReconnectAll, mono);
        self.apply_reconcile_action(&action);
        let Some(generation) = self.reconciler.pending_probe() else {
            return;
        };
        let provider = match cameras.first() {
            Some(camera) => camera.provider.as_str().to_owned(),
            None => "prophesee".to_owned(),
        };
        let enumerated = cameras
            .iter()
            .map(|camera| core_enumerated_camera(camera))
            .collect();
        let action = self.reconciler.complete_probe(
            generation,
            CameraProbeOutcome::Enumerated(enumerated),
            mono,
            &provider,
        );
        self.apply_reconcile_action(&action);
    }

    fn attempt_identity(&self) -> Option<(u64, CoreCameraIdentity)> {
        match self.reconciler.connection() {
            CameraConnection::Opening {
                generation,
                identity,
                ..
            } if self.opening_announced == Some(generation.sequence()) => {
                Some((generation.sequence(), identity.clone()))
            }
            CameraConnection::Open {
                generation,
                identity,
            } => Some((generation.sequence(), identity.clone())),
            _ => None,
        }
    }

    pub fn begin_probe(
        &mut self,
        origin: CameraDiscoveryOrigin,
    ) -> Option<(u64, CameraDiscoveryOrigin)> {
        if self.probe_in_flight {
            let origin = self.coalesced_probe_origin(origin);
            let generation = self.begin_search();
            if !matches!(self.lifecycle, DiscoveryLifecycle::Searching { .. }) {
                self.pending_probe = None;
                return None;
            }
            self.pending_probe = Some((generation, origin));
            return None;
        }
        let generation = self.begin_search();
        if !matches!(self.lifecycle, DiscoveryLifecycle::Searching { .. }) {
            return None;
        }
        let mut adopted = None;
        if let Some(reserved) = self.reserved_core_probe.take() {
            if matches!(origin, CameraDiscoveryOrigin::UsbEvent)
                && self.reconciler.pending_probe() == Some(reserved)
            {
                adopted = Some(reserved);
            } else {
                self.reset_reconciler_core();
            }
        }
        if adopted.is_none() {
            let mono = self.mono_time(Instant::now());
            let action = self.reconciler.trigger(origin.reconcile_trigger(), mono);
            self.apply_reconcile_action(&action);
            adopted = self.reconciler.pending_probe();
        }
        let Some(_) = adopted else {
            self.lifecycle = DiscoveryLifecycle::Cancelled {
                last_generation: generation,
            };
            return None;
        };
        self.probe_in_flight = true;
        self.running_probe_origin = Some(origin);
        self.reserved_core_probe = None;
        Some((generation, origin))
    }

    pub fn next_probe_after_finish(&mut self) -> Option<(u64, CameraDiscoveryOrigin)> {
        self.running_probe_origin = None;
        if let Some((generation, origin)) = self.pending_probe.take() {
            if self.reconciler.pending_probe().is_none() {
                let mono = self.mono_time(Instant::now());
                let action = self.reconciler.trigger(origin.reconcile_trigger(), mono);
                self.apply_reconcile_action(&action);
            }
            self.running_probe_origin = Some(origin);
            return Some((generation, origin));
        }
        self.probe_in_flight = false;
        None
    }

    pub fn finish(
        &mut self,
        generation: u64,
        result: Result<Vec<DiscoveredCamera>, CameraDiscoveryError>,
    ) -> bool {
        let DiscoveryLifecycle::Searching {
            generation: active_generation,
        } = self.lifecycle
        else {
            return false;
        };
        if generation != active_generation {
            return false;
        }
        let core_outcome = match &result {
            Ok(cameras) => CameraProbeOutcome::Enumerated(
                cameras
                    .iter()
                    .filter(|camera| camera.is_supported())
                    .map(core_enumerated_camera)
                    .collect(),
            ),
            Err(error) => CameraProbeOutcome::EnumerationFailed(core_discovery_error(error)),
        };
        let provider = match &result {
            Ok(cameras) => match cameras.iter().find(|camera| camera.is_supported()) {
                Some(camera) => camera.provider.as_str().to_owned(),
                None => "prophesee".to_owned(),
            },
            Err(_) => "prophesee".to_owned(),
        };
        let state = match result {
            Ok(cameras) if cameras.is_empty() => CameraDiscoveryState::NotFound,
            Ok(cameras) => CameraDiscoveryState::Detected(cameras),
            Err(error) => CameraDiscoveryState::Failed(error.to_string()),
        };
        self.lifecycle = DiscoveryLifecycle::Finished {
            state,
            last_generation: active_generation,
        };
        self.state_revision = self.state_revision.wrapping_add(1);
        if let Some(core_generation) = self.reconciler.pending_probe() {
            let mono = self.mono_time(Instant::now());
            let action =
                self.reconciler
                    .complete_probe(core_generation, core_outcome, mono, &provider);
            self.apply_reconcile_action(&action);
        }
        true
    }

    pub fn cancel(&mut self) {
        let last_generation = self.lifecycle.last_generation().saturating_add(1);
        self.lifecycle = DiscoveryLifecycle::Cancelled { last_generation };
        self.state_revision = self.state_revision.wrapping_add(1);
        self.pending_probe = None;
        self.running_probe_origin = None;
        self.probe_in_flight = false;
        self.reset_reconciler_core();
    }

    pub fn auto_connect_prompt(&self) -> Option<&CameraAttachNotice> {
        self.prompt.as_ref()
    }

    #[cfg(test)]
    pub fn update_auto_connect(&mut self, availability: CameraAvailability) -> AutoConnectDecision {
        self.update_auto_connect_at(availability, Instant::now())
    }

    pub fn update_auto_connect_at(
        &mut self,
        availability: CameraAvailability,
        now: Instant,
    ) -> AutoConnectDecision {
        let state = self.state().clone();
        match &state {
            CameraDiscoveryState::Unknown | CameraDiscoveryState::Searching => {
                return AutoConnectDecision::Idle;
            }
            CameraDiscoveryState::Failed(_) => {
                self.prompt = None;
                return AutoConnectDecision::Idle;
            }
            CameraDiscoveryState::NotFound => {
                self.reset_reconciler_core();
                return AutoConnectDecision::Idle;
            }
            CameraDiscoveryState::Detected(_) => {}
        }
        let supported = state.supported_cameras();
        if supported.is_empty() {
            self.reset_reconciler_core();
            return AutoConnectDecision::Idle;
        }
        let camera = if supported.len() == 1 {
            match supported.first() {
                Some(camera) => (*camera).clone(),
                None => return AutoConnectDecision::Idle,
            }
        } else {
            let selected = match self.reconciler.connection() {
                CameraConnection::Opening { identity, .. }
                | CameraConnection::Open { identity, .. }
                | CameraConnection::RetryWait { identity, .. } => {
                    matching_camera(&supported, identity)
                }
                _ => None,
            };
            match selected {
                Some(camera) => camera,
                None => {
                    let ambiguous = match self.reconciler.connection() {
                        CameraConnection::Ambiguous { candidates, .. } => {
                            candidates.len() == supported.len()
                        }
                        _ => false,
                    };
                    if ambiguous {
                        self.opening_announced = None;
                        self.opening_deadline = None;
                        self.prompt = None;
                        self.scheduled_wake = None;
                    } else {
                        self.ensure_ambiguity_in_core(&supported, now);
                    }
                    return AutoConnectDecision::Multiple {
                        supported_count: supported.len(),
                    };
                }
            }
        };
        let core_camera = core_camera_selector(&camera);
        if matches!(
            self.reconciler.connection(),
            CameraConnection::Discovering { .. } | CameraConnection::WaitingForDevice { .. }
        ) && (self.reserved_core_probe.is_some() || self.probe_in_flight)
        {
            return AutoConnectDecision::Idle;
        }
        let tracked_identity = match self.reconciler.connection() {
            CameraConnection::Opening { identity, .. }
            | CameraConnection::Open { identity, .. }
            | CameraConnection::RetryWait { identity, .. } => Some(identity.clone()),
            CameraConnection::Failed {
                identity: Some(identity),
                ..
            } => Some(identity.clone()),
            _ => None,
        };
        if let Some(tracked) = tracked_identity
            && tracked.selector != core_camera
        {
            self.reset_reconciler_core();
        }
        let timeout_identity = match self.reconciler.connection() {
            CameraConnection::Opening {
                generation,
                identity,
                ..
            } if self.opening_announced == Some(generation.sequence())
                && self
                    .opening_deadline
                    .is_some_and(|deadline| now >= deadline) =>
            {
                Some(identity.clone())
            }
            _ => None,
        };
        if let Some(identity) = timeout_identity {
            if !self.fail_open_attempt(identity, AutoConnectFailureClass::Transient, now) {
                eprintln!("camera auto-connect timeout could not record the failed open attempt");
            }
            return AutoConnectDecision::Idle;
        }
        let connection = self.reconciler.connection().clone();
        match connection {
            CameraConnection::Opening { .. }
            | CameraConnection::Open { .. }
            | CameraConnection::RetryWait { .. }
            | CameraConnection::Failed {
                identity: Some(_), ..
            } => {}
            CameraConnection::Discovering { .. } | CameraConnection::WaitingForDevice { .. } => {
                if (self.reserved_core_probe.is_some() || self.probe_in_flight)
                    || !self.open_single_camera_in_core(&camera, now)
                {
                    return AutoConnectDecision::Idle;
                }
            }
            CameraConnection::Disabled
            | CameraConnection::Ambiguous { .. }
            | CameraConnection::Failed { identity: None, .. } => {
                if !self.open_single_camera_in_core(&camera, now) {
                    return AutoConnectDecision::Idle;
                }
            }
        }
        match self.reconciler.connection().clone() {
            CameraConnection::Opening { generation, .. } => {
                if self.opening_announced == Some(generation.sequence()) {
                    return AutoConnectDecision::Idle;
                }
                if let Some(reason) = availability.busy_reason(CameraConnectScope::Auto) {
                    let notice = CameraAttachNotice { camera, reason };
                    self.prompt = Some(notice.clone());
                    self.scheduled_wake = None;
                    return AutoConnectDecision::Prompt(notice);
                }
                self.opening_announced = Some(generation.sequence());
                self.opening_deadline = Some(now + AUTO_CONNECT_CONNECT_TIMEOUT);
                self.prompt = None;
                self.scheduled_wake = None;
                AutoConnectDecision::Connect(camera)
            }
            CameraConnection::Open { .. } => {
                self.prompt = None;
                AutoConnectDecision::Idle
            }
            CameraConnection::RetryWait {
                identity, retry_at, ..
            } => {
                if self.mono_time(now) < retry_at {
                    return AutoConnectDecision::Idle;
                }
                let mono = self.mono_time(now);
                let action = self
                    .reconciler
                    .trigger(CameraReconcileTrigger::RetryDeadline, mono);
                self.apply_reconcile_action(&action);
                if availability.busy_reason(CameraConnectScope::Auto).is_some() {
                    if let Some(pending) = self.reconciler.pending_probe() {
                        let action = self.reconciler.complete_probe(
                            pending,
                            CameraProbeOutcome::OpenFailed {
                                identity,
                                failure: CameraOpenFailure::new(
                                    CoreCameraOpenErrorKind::Busy,
                                    "camera busy at retry deadline",
                                ),
                            },
                            mono,
                            "prophesee",
                        );
                        self.apply_reconcile_action(&action);
                    }
                    return AutoConnectDecision::Idle;
                }
                let Some(pending) = self.reconciler.pending_probe() else {
                    return AutoConnectDecision::Idle;
                };
                let provider = camera.provider.as_str().to_owned();
                let action = self.reconciler.complete_probe(
                    pending,
                    CameraProbeOutcome::Enumerated(vec![core_enumerated_camera(&camera)]),
                    mono,
                    &provider,
                );
                self.apply_reconcile_action(&action);
                let opened = self.reconciler.connection().clone();
                match opened {
                    CameraConnection::Opening { generation, .. } => {
                        self.opening_announced = Some(generation.sequence());
                        self.opening_deadline = Some(now + AUTO_CONNECT_CONNECT_TIMEOUT);
                        self.prompt = None;
                        self.scheduled_wake = None;
                        AutoConnectDecision::Connect(camera)
                    }
                    _ => AutoConnectDecision::Idle,
                }
            }
            CameraConnection::Failed {
                identity: Some(_), ..
            }
            | CameraConnection::Failed { identity: None, .. }
            | CameraConnection::Disabled
            | CameraConnection::Discovering { .. }
            | CameraConnection::WaitingForDevice { .. }
            | CameraConnection::Ambiguous { .. } => {
                self.prompt = None;
                AutoConnectDecision::Idle
            }
        }
    }

    pub fn mark_active_identity(&mut self, identity: CameraIdentity) {
        self.reset_reconciler_core();
        let mono = self.mono_time(Instant::now());
        let action = self
            .reconciler
            .trigger(CameraReconcileTrigger::ManualReconnectAll, mono);
        self.apply_reconcile_action(&action);
        let Some(generation) = self.reconciler.pending_probe() else {
            return;
        };
        let action = self.reconciler.complete_probe(
            generation,
            CameraProbeOutcome::OpenSucceeded {
                identity: core_identity_from_identity(&identity),
            },
            mono,
            "prophesee",
        );
        self.apply_reconcile_action(&action);
        self.opening_announced = None;
        self.opening_deadline = None;
        self.prompt = None;
        self.scheduled_wake = None;
    }

    pub fn reset_auto_connect_attempt(&mut self) {
        self.reset_reconciler_core();
    }

    pub fn reconcile_topology_trigger(
        &mut self,
        trigger: CameraReconcileTrigger,
        now: Instant,
    ) -> CameraReconcileAction {
        let mono = self.mono_time(now);
        let action = self.reconciler.trigger(trigger, mono);
        self.apply_reconcile_action(&action);
        self.prompt = None;
        self.scheduled_wake = None;
        self.opening_announced = None;
        self.opening_deadline = None;
        self.reserved_core_probe = if self.probe_in_flight {
            None
        } else {
            self.reconciler.pending_probe()
        };
        action
    }

    pub fn reset_auto_connect_for_topology_change(&mut self, now: Instant) {
        drop(self.reconcile_topology_trigger(CameraReconcileTrigger::HotplugAttach, now));
    }

    pub fn connecting_auto_connect_generation(&self) -> Option<u64> {
        match self.reconciler.connection() {
            CameraConnection::Opening { generation, .. }
                if self.opening_announced == Some(generation.sequence()) =>
            {
                Some(generation.sequence())
            }
            _ => None,
        }
    }

    pub fn auto_connect_failure_tracking_generation(&self) -> Option<u64> {
        self.attempt_identity().map(|(generation, _)| generation)
    }

    pub fn record_auto_connect_connected(&mut self, generation: u64) -> bool {
        let CameraConnection::Opening {
            generation: current,
            identity,
            ..
        } = self.reconciler.connection().clone()
        else {
            return false;
        };
        if current.sequence() != generation || self.opening_announced != Some(generation) {
            return false;
        }
        let mono = self.mono_time(Instant::now());
        let action = self
            .reconciler
            .trigger(CameraReconcileTrigger::Startup, mono);
        self.apply_reconcile_action(&action);
        let Some(pending) = self.reconciler.pending_probe() else {
            return false;
        };
        let action = self.reconciler.complete_probe(
            pending,
            CameraProbeOutcome::OpenSucceeded { identity },
            mono,
            "prophesee",
        );
        self.apply_reconcile_action(&action);
        self.opening_announced = None;
        self.opening_deadline = None;
        self.prompt = None;
        self.scheduled_wake = None;
        true
    }

    pub fn record_auto_connect_failure(
        &mut self,
        generation: u64,
        failure_class: AutoConnectFailureClass,
        now: Instant,
    ) -> bool {
        let Some((current, identity)) = self.attempt_identity() else {
            return false;
        };
        if current != generation {
            return false;
        }
        self.fail_open_attempt(identity, failure_class, now)
    }

    fn retry_deadline(&self) -> Option<(u64, Instant)> {
        match self.reconciler.connection() {
            CameraConnection::Opening { generation, .. }
                if self.opening_announced == Some(generation.sequence()) =>
            {
                self.opening_deadline
                    .map(|deadline| (generation.sequence(), deadline))
            }
            CameraConnection::RetryWait {
                generation,
                retry_at,
                ..
            } => Some((generation.sequence(), self.instant_from_mono(*retry_at))),
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn auto_connect_retry_deadline(&self) -> Option<Instant> {
        self.retry_deadline().map(|(_, deadline)| deadline)
    }

    fn unscheduled_retry_wake(&mut self) -> Option<(u64, Instant)> {
        let Some((generation, deadline)) = self.retry_deadline() else {
            self.scheduled_wake = None;
            return None;
        };
        if let Some(scheduled) = self.scheduled_wake
            && scheduled.generation == generation
            && scheduled.deadline == deadline
        {
            return None;
        }
        self.next_wake_token = self.next_wake_token.wrapping_add(1).max(1);
        let token = self.next_wake_token;
        self.scheduled_wake = Some(ScheduledAutoConnectWake {
            token,
            generation,
            deadline,
        });
        Some((token, deadline))
    }

    fn clear_retry_wake(&mut self, token: u64) -> bool {
        if self
            .scheduled_wake
            .is_some_and(|scheduled| scheduled.token == token)
        {
            self.scheduled_wake = None;
            true
        } else {
            false
        }
    }

    pub fn auto_connect_retry_wake(&mut self) -> Option<(u64, Instant)> {
        self.unscheduled_retry_wake()
    }

    pub fn clear_auto_connect_retry_wake(&mut self, token: u64) -> bool {
        self.clear_retry_wake(token)
    }

    #[cfg(test)]
    fn force_last_generation_for_test(&mut self, last_generation: u64) {
        self.lifecycle = DiscoveryLifecycle::Finished {
            state: CameraDiscoveryState::Unknown,
            last_generation,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use native_camera::{
        CameraCapabilities, CameraModelId, CameraProviderId, CameraSupport,
        CameraUnsupportedReason, CameraUsbSpeed,
    };

    fn camera(display_name: &str, serial: Option<&str>, supported: bool) -> DiscoveredCamera {
        DiscoveredCamera {
            provider: CameraProviderId::new("fixture"),
            model: CameraModelId::new(format!("fixture-{display_name}")),
            display_name: display_name.into(),
            serial: serial.map_or(CameraSerial::Unavailable, |serial| {
                CameraSerial::Known(serial.into())
            }),
            bus_number: 1,
            address: u8::try_from(display_name.len()).unwrap_or(1),
            speed: CameraUsbSpeed::Super,
            support: if supported {
                CameraSupport::Supported
            } else {
                CameraSupport::Unsupported(CameraUnsupportedReason::ProviderAdapterMissing)
            },
            capabilities: CameraCapabilities::Unknown,
        }
    }

    fn detected(cameras: Vec<DiscoveredCamera>) -> CameraDiscoveryState {
        CameraDiscoveryState::Detected(cameras)
    }

    struct FixedSource(Vec<DiscoveredCamera>);

    impl CameraDiscoverySource for FixedSource {
        fn discover(&self) -> Result<Vec<DiscoveredCamera>, CameraDiscoveryError> {
            Ok(self.0.clone())
        }
    }

    #[test]
    #[ignore = "requires a connected event camera"]
    fn live_catalog_discovers_the_connected_camera() {
        let cameras = CameraCatalog::builtin()
            .discover()
            .expect("USB camera discovery");
        for camera in &cameras {
            eprintln!(
                "camera: {} serial {:?} bus {} address {} support {:?}",
                camera.display_name,
                camera.serial,
                camera.bus_number,
                camera.address,
                camera.support
            );
        }
        assert!(
            cameras.iter().any(|camera| camera.is_supported()),
            "no supported camera found: {cameras:?}"
        );
    }

    #[test]
    fn manual_connect_starts_the_only_supported_camera() {
        let camera = camera("Imaging Camera", Some("SN-1"), true);
        let decision = manual_connect_decision(
            &detected(vec![camera.clone()]),
            CameraAvailability::default(),
        );
        assert_eq!(decision, ManualConnectDecision::Connect(camera));
        assert_eq!(decision.status_message(), None);
    }

    #[test]
    fn manual_connect_reports_no_camera_with_usb_and_power_guidance() {
        for state in [
            CameraDiscoveryState::NotFound,
            CameraDiscoveryState::Failed("USB enumeration failed".into()),
        ] {
            let decision = manual_connect_decision(&state, CameraAvailability::default());
            assert_eq!(decision, ManualConnectDecision::NoCamera);
            let message = decision
                .status_message()
                .expect("camera discovery test operation");
            assert!(message.contains("USB"));
            assert!(message.contains("power"));
        }
        assert_eq!(
            manual_connect_decision(
                &CameraDiscoveryState::Unknown,
                CameraAvailability::default()
            ),
            ManualConnectDecision::NotReady
        );
    }

    #[test]
    fn manual_connect_reports_multiple_supported_cameras_without_guessing() {
        let decision = manual_connect_decision(
            &detected(vec![
                camera("First Camera", Some("SN-1"), true),
                camera("Second Camera", Some("SN-2"), true),
                camera("Other USB device", None, false),
            ]),
            CameraAvailability::default(),
        );
        assert_eq!(
            decision,
            ManualConnectDecision::Multiple { supported_count: 2 }
        );
        assert!(
            decision
                .status_message()
                .expect("camera discovery test operation")
                .contains("Disconnect all but one")
        );
    }

    #[test]
    fn manual_connect_ignores_unsupported_devices_beside_one_supported_camera() {
        let supported = camera("Imaging Camera", Some("SN-1"), true);
        let decision = manual_connect_decision(
            &detected(vec![
                supported.clone(),
                camera("Other USB device", None, false),
            ]),
            CameraAvailability::default(),
        );
        assert_eq!(decision, ManualConnectDecision::Connect(supported));
    }

    #[test]
    fn manual_connect_reports_a_connected_unsupported_camera() {
        let decision = manual_connect_decision(
            &detected(vec![camera("Other Camera", None, false)]),
            CameraAvailability::default(),
        );
        assert!(matches!(decision, ManualConnectDecision::Unsupported(_)));
        assert!(
            decision
                .status_message()
                .expect("camera discovery test operation")
                .contains("no camera adapter")
        );
    }

    #[test]
    fn manual_connect_refuses_an_active_session_and_recording() {
        for (availability, reason) in [
            (
                CameraAvailability::PreviewSession,
                CameraBusyReason::Session,
            ),
            (CameraAvailability::Recording, CameraBusyReason::Recording),
        ] {
            assert_eq!(
                manual_connect_decision(
                    &detected(vec![camera("Imaging Camera", Some("SN-1"), true)]),
                    availability,
                ),
                ManualConnectDecision::Busy(reason)
            );
        }
    }

    fn probe_result(
        discovery: &mut CameraDiscovery,
        origin: CameraDiscoveryOrigin,
        result: Result<Vec<DiscoveredCamera>, CameraDiscoveryError>,
    ) {
        let (generation, _) = discovery.begin_probe(origin).expect("probe begins");
        assert!(discovery.finish(generation, result));
        assert!(discovery.next_probe_after_finish().is_none());
    }

    fn discovery_for(cameras: Vec<DiscoveredCamera>) -> CameraDiscovery {
        let mut discovery = CameraDiscovery::new(Arc::new(FixedSource(cameras.clone())));
        probe_result(&mut discovery, CameraDiscoveryOrigin::Startup, Ok(cameras));
        discovery
    }

    #[test]
    fn auto_connect_starts_once_and_waits_for_a_new_attach_identity() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        let mut discovery = discovery_for(vec![attached.clone()]);
        assert_eq!(
            discovery.update_auto_connect(CameraAvailability::default()),
            AutoConnectDecision::Connect(attached.clone())
        );
        assert_eq!(
            discovery.update_auto_connect(CameraAvailability::default()),
            AutoConnectDecision::Idle
        );
        probe_result(
            &mut discovery,
            CameraDiscoveryOrigin::Startup,
            Ok(Vec::new()),
        );
        assert_eq!(
            discovery.update_auto_connect(CameraAvailability::default()),
            AutoConnectDecision::Idle
        );
        let replacement = camera("Replacement Camera", Some("SN-2"), true);
        probe_result(
            &mut discovery,
            CameraDiscoveryOrigin::Startup,
            Ok(vec![replacement.clone()]),
        );
        assert_eq!(
            discovery.update_auto_connect(CameraAvailability::default()),
            AutoConnectDecision::Connect(replacement)
        );
        probe_result(
            &mut discovery,
            CameraDiscoveryOrigin::Startup,
            Ok(vec![attached.clone()]),
        );
        assert_eq!(
            discovery.update_auto_connect(CameraAvailability::default()),
            AutoConnectDecision::Connect(attached)
        );
    }

    #[test]
    fn auto_connect_prompts_instead_of_interrupting_busy_activity() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        for (availability, reason) in [
            (
                CameraAvailability::PreviewSession,
                CameraBusyReason::Session,
            ),
            (CameraAvailability::Recording, CameraBusyReason::Recording),
            (
                CameraAvailability::ReplayActive,
                CameraBusyReason::ReplayActive,
            ),
            (
                CameraAvailability::ReplayLoaded,
                CameraBusyReason::ReplayLoaded,
            ),
            (CameraAvailability::Closing, CameraBusyReason::Closing),
        ] {
            let mut discovery = discovery_for(vec![attached.clone()]);
            let decision = discovery.update_auto_connect(availability);
            let AutoConnectDecision::Prompt(notice) = decision else {
                panic!("expected prompt for {reason:?}");
            };
            assert_eq!(notice.reason, reason);
            assert_eq!(notice.label(), "Camera detected");
            assert!(notice.description().contains("Imaging Camera"));
            assert_eq!(discovery.auto_connect_prompt(), Some(&notice));
        }
    }

    #[test]
    fn camera_availability_keeps_one_busy_priority_and_manual_ignores_loaded_replays() {
        assert_eq!(
            CameraAvailability::resolve(true, true, true, true, true),
            CameraAvailability::Closing
        );
        assert_eq!(
            CameraAvailability::resolve(false, true, true, true, true),
            CameraAvailability::Recording
        );
        assert_eq!(
            CameraAvailability::resolve(false, false, true, true, true),
            CameraAvailability::ReplayActive
        );
        assert_eq!(
            CameraAvailability::resolve(false, false, false, true, true),
            CameraAvailability::PreviewSession
        );
        assert_eq!(
            CameraAvailability::resolve(false, false, false, false, true),
            CameraAvailability::ReplayLoaded
        );
        assert_eq!(
            CameraAvailability::resolve(false, false, false, false, false),
            CameraAvailability::Available
        );
        assert_eq!(
            CameraAvailability::ReplayLoaded.busy_reason(CameraConnectScope::Manual),
            None
        );
        assert_eq!(
            CameraAvailability::ReplayLoaded.busy_reason(CameraConnectScope::Auto),
            Some(CameraBusyReason::ReplayLoaded)
        );
        assert_eq!(
            CameraAvailability::Available.busy_reason(CameraConnectScope::Auto),
            None
        );
    }

    #[test]
    fn auto_connect_resumes_after_busy_activity_becomes_idle() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        let mut discovery = discovery_for(vec![attached.clone()]);
        assert!(matches!(
            discovery.update_auto_connect(CameraAvailability::PreviewSession),
            AutoConnectDecision::Prompt(_)
        ));
        assert_eq!(
            discovery.update_auto_connect(CameraAvailability::default()),
            AutoConnectDecision::Connect(attached)
        );
    }

    #[test]
    fn detach_clears_the_auto_connect_identity() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        let mut discovery = discovery_for(vec![attached.clone()]);
        assert!(matches!(
            discovery.update_auto_connect(CameraAvailability::default()),
            AutoConnectDecision::Connect(_)
        ));
        probe_result(
            &mut discovery,
            CameraDiscoveryOrigin::Startup,
            Ok(Vec::new()),
        );
        assert_eq!(
            discovery.update_auto_connect(CameraAvailability::default()),
            AutoConnectDecision::Idle
        );
        probe_result(
            &mut discovery,
            CameraDiscoveryOrigin::Startup,
            Ok(vec![camera("Imaging Camera", Some("SN-1"), false)]),
        );
        assert_eq!(
            discovery.update_auto_connect(CameraAvailability::default()),
            AutoConnectDecision::Idle
        );
        probe_result(
            &mut discovery,
            CameraDiscoveryOrigin::Startup,
            Ok(vec![attached.clone()]),
        );
        assert_eq!(
            discovery.update_auto_connect(CameraAvailability::default()),
            AutoConnectDecision::Connect(attached)
        );
    }

    #[test]
    fn transient_discovery_keeps_the_auto_connect_identity() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        let mut discovery = discovery_for(vec![attached.clone()]);
        assert!(matches!(
            discovery.update_auto_connect(CameraAvailability::default()),
            AutoConnectDecision::Connect(_)
        ));
        let connecting = discovery
            .connecting_auto_connect_generation()
            .expect("connecting generation");
        discovery.begin_search();
        assert_eq!(
            discovery.update_auto_connect(CameraAvailability::default()),
            AutoConnectDecision::Idle
        );
        assert_eq!(
            discovery.connecting_auto_connect_generation(),
            Some(connecting)
        );
        let generation = discovery.begin_search();
        assert!(discovery.finish(
            generation,
            Err(CameraDiscoveryError::Usb("device list unavailable".into()))
        ));
        assert_eq!(
            discovery.update_auto_connect(CameraAvailability::default()),
            AutoConnectDecision::Idle
        );
        assert_eq!(
            discovery.connecting_auto_connect_generation(),
            Some(connecting)
        );
        let generation = discovery.begin_search();
        assert!(discovery.finish(generation, Ok(vec![attached])));
        assert_eq!(
            discovery.update_auto_connect(CameraAvailability::default()),
            AutoConnectDecision::Idle
        );
    }

    #[test]
    fn multiple_supported_cameras_are_never_auto_connected() {
        let mut discovery = discovery_for(vec![
            camera("First Camera", Some("SN-1"), true),
            camera("Second Camera", Some("SN-2"), true),
        ]);
        assert_eq!(
            discovery.update_auto_connect(CameraAvailability::default()),
            AutoConnectDecision::Multiple { supported_count: 2 }
        );
        assert!(matches!(
            discovery.reconciliation_connection(),
            CameraConnection::Ambiguous { candidates, .. } if candidates.len() == 2
        ));
    }

    #[test]
    fn discovery_results_are_generation_checked() {
        let mut discovery = CameraDiscovery::new(Arc::new(FixedSource(Vec::new())));
        let first = discovery.begin_search();
        assert!(discovery.state().is_searching());
        let second = discovery.begin_search();
        assert!(!discovery.finish(first, Ok(vec![camera("Stale Camera", None, true)])));
        assert!(discovery.state().is_searching());
        assert!(discovery.finish(
            second,
            Err(CameraDiscoveryError::Usb("device list unavailable".into()))
        ));
        assert_eq!(
            discovery.state(),
            &CameraDiscoveryState::Failed(
                "USB device enumeration failed: device list unavailable".into()
            )
        );
        let cancelled = discovery.begin_search();
        discovery.cancel();
        assert_eq!(discovery.state(), &CameraDiscoveryState::Unknown);
        assert!(!discovery.state().is_searching());
        assert!(!discovery.finish(cancelled, Ok(Vec::new())));
    }

    #[test]
    fn camera_activity_typed_model_preserves_availability_priority() {
        let activity = CameraActivity {
            lifecycle: AppLifecycleActivity::Closing,
            recording: RecordingActivity::Active,
            replay: ReplayActivity::Active,
            preview: PreviewActivity::Active,
            replay_selection: ReplaySelection::Loaded,
        };
        assert_eq!(activity.availability(), CameraAvailability::Closing);
        let activity = CameraActivity {
            lifecycle: AppLifecycleActivity::Running,
            ..activity
        };
        assert_eq!(activity.availability(), CameraAvailability::Recording);
        let activity = CameraActivity {
            recording: RecordingActivity::Inactive,
            ..activity
        };
        assert_eq!(activity.availability(), CameraAvailability::ReplayActive);
        let activity = CameraActivity {
            replay: ReplayActivity::Inactive,
            ..activity
        };
        assert_eq!(activity.availability(), CameraAvailability::PreviewSession);
        let activity = CameraActivity {
            preview: PreviewActivity::Inactive,
            ..activity
        };
        assert_eq!(activity.availability(), CameraAvailability::ReplayLoaded);
        let activity = CameraActivity {
            replay_selection: ReplaySelection::Empty,
            ..activity
        };
        assert_eq!(activity.availability(), CameraAvailability::Available);
    }

    #[test]
    fn discovery_generation_exhaustion_is_rejected_without_wrapping() {
        let mut discovery = CameraDiscovery::new(Arc::new(FixedSource(Vec::new())));
        discovery.force_last_generation_for_test(u64::MAX);
        assert_eq!(discovery.begin_search(), u64::MAX);
        assert!(!discovery.state().is_searching());
        assert!(!discovery.finish(u64::MAX, Ok(Vec::new())));
    }

    #[test]
    fn cancel_clears_auto_connect_prompt_and_rejects_late_completion() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        let mut discovery = CameraDiscovery::new(Arc::new(FixedSource(vec![attached.clone()])));
        let first = discovery.begin_search();
        assert!(discovery.finish(first, Ok(vec![attached])));
        assert!(matches!(
            discovery.update_auto_connect(CameraAvailability::PreviewSession),
            AutoConnectDecision::Prompt(_)
        ));
        assert!(discovery.auto_connect_prompt().is_some());
        let second = discovery.begin_search();
        discovery.cancel();
        assert!(discovery.auto_connect_prompt().is_none());
        assert!(!discovery.finish(second, Ok(Vec::new())));
    }

    #[test]
    fn auto_connect_transient_failure_retries_after_deadline_with_new_generation() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        let mut discovery = discovery_for(vec![attached.clone()]);
        let start = Instant::now();
        assert_eq!(
            discovery.update_auto_connect_at(CameraAvailability::default(), start),
            AutoConnectDecision::Connect(attached.clone())
        );
        let first_generation = discovery
            .connecting_auto_connect_generation()
            .expect("connecting attempt generation");
        assert_eq!(
            discovery.update_auto_connect_at(CameraAvailability::default(), start),
            AutoConnectDecision::Idle
        );
        assert!(discovery.record_auto_connect_failure(
            first_generation,
            AutoConnectFailureClass::Transient,
            start
        ));
        let (generation, retry_at) = discovery
            .retry_deadline()
            .expect("transient failure schedules retry");
        assert!(generation > first_generation);
        assert_eq!(retry_at, start + Duration::from_millis(100));
        assert_eq!(
            discovery.update_auto_connect_at(
                CameraAvailability::default(),
                retry_at - Duration::from_millis(1)
            ),
            AutoConnectDecision::Idle
        );
        assert_eq!(
            discovery.update_auto_connect_at(CameraAvailability::default(), retry_at),
            AutoConnectDecision::Connect(attached.clone())
        );
        let second_generation = discovery
            .connecting_auto_connect_generation()
            .expect("retry generation");
        assert!(second_generation > first_generation);
        assert!(
            !discovery.record_auto_connect_failure(
                first_generation,
                AutoConnectFailureClass::Transient,
                retry_at
            ),
            "stale failure from the prior generation must be rejected"
        );
        assert!(discovery.record_auto_connect_failure(
            second_generation,
            AutoConnectFailureClass::Transient,
            retry_at
        ));
        let (third_generation, next_retry) = discovery
            .retry_deadline()
            .expect("second transient failure backs off");
        assert!(third_generation > second_generation);
        assert_eq!(next_retry, retry_at + Duration::from_millis(200));
    }

    #[test]
    fn auto_connect_connecting_attempt_times_out_into_transient_backoff() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        let mut discovery = discovery_for(vec![attached.clone()]);
        let start = Instant::now();
        assert_eq!(
            discovery.update_auto_connect_at(CameraAvailability::default(), start),
            AutoConnectDecision::Connect(attached.clone())
        );
        let generation = discovery
            .connecting_auto_connect_generation()
            .expect("camera discovery test operation");
        let (scheduled_generation, deadline) = discovery
            .retry_deadline()
            .expect("connecting attempt schedules its timeout wake");
        assert_eq!(scheduled_generation, generation);
        assert_eq!(deadline, start + AUTO_CONNECT_CONNECT_TIMEOUT);
        assert_eq!(
            discovery.update_auto_connect_at(
                CameraAvailability::default(),
                deadline - Duration::from_millis(1)
            ),
            AutoConnectDecision::Idle
        );
        assert_eq!(
            discovery.update_auto_connect_at(CameraAvailability::default(), deadline),
            AutoConnectDecision::Idle
        );
        let (retry_generation, retry_at) = discovery
            .retry_deadline()
            .expect("timed-out connection backs off for retry");
        assert!(retry_generation > generation);
        assert_eq!(retry_at, deadline + Duration::from_millis(100));
        assert_eq!(
            discovery.update_auto_connect_at(CameraAvailability::default(), retry_at),
            AutoConnectDecision::Connect(attached)
        );
        assert!(
            discovery
                .connecting_auto_connect_generation()
                .expect("camera discovery test operation")
                > generation
        );
    }

    #[test]
    fn topology_change_closes_current_connection_for_fresh_revalidation() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        let mut discovery = discovery_for(vec![attached.clone()]);
        let start = Instant::now();
        assert_eq!(
            discovery.update_auto_connect_at(CameraAvailability::default(), start),
            AutoConnectDecision::Connect(attached.clone())
        );
        let first_generation = discovery
            .connecting_auto_connect_generation()
            .expect("camera discovery test operation");
        assert!(discovery.record_auto_connect_connected(first_generation));
        assert!(matches!(
            discovery.reconciliation_connection(),
            CameraConnection::Open { .. }
        ));
        discovery.reset_auto_connect_for_topology_change(start + Duration::from_secs(1));
        assert!(matches!(
            discovery.reconciliation_connection(),
            CameraConnection::Discovering { .. }
        ));
        assert!(discovery.reserved_core_probe.is_some());
        assert_eq!(discovery.connecting_auto_connect_generation(), None);
        assert!(!discovery.record_auto_connect_failure(
            first_generation,
            AutoConnectFailureClass::Transient,
            start + Duration::from_secs(1)
        ));
        let (probe_generation, _) = discovery
            .begin_probe(CameraDiscoveryOrigin::UsbEvent)
            .expect("topology revalidation probe");
        assert!(matches!(
            discovery.reconciliation_connection(),
            CameraConnection::Discovering { .. }
        ));
        assert!(discovery.finish(probe_generation, Ok(vec![attached.clone()])));
        assert_eq!(
            discovery.update_auto_connect_at(
                CameraAvailability::default(),
                start + Duration::from_secs(2)
            ),
            AutoConnectDecision::Connect(attached)
        );
        assert!(
            discovery
                .connecting_auto_connect_generation()
                .expect("camera discovery test operation")
                > first_generation
        );
    }

    #[test]
    fn auto_connect_wake_tokens_isolate_stale_callbacks_and_reschedule_new_deadlines() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        let mut discovery = discovery_for(vec![attached.clone()]);
        let start = Instant::now();
        assert!(matches!(
            discovery.update_auto_connect_at(CameraAvailability::default(), start),
            AutoConnectDecision::Connect(_)
        ));
        let first_deadline = start + AUTO_CONNECT_CONNECT_TIMEOUT;
        let (first_token, scheduled_deadline) = discovery
            .auto_connect_retry_wake()
            .expect("connecting wake scheduled");
        assert_eq!(scheduled_deadline, first_deadline);
        assert!(discovery.auto_connect_retry_wake().is_none());
        let generation = discovery
            .connecting_auto_connect_generation()
            .expect("camera discovery test operation");
        assert!(discovery.record_auto_connect_failure(
            generation,
            AutoConnectFailureClass::Transient,
            start + Duration::from_secs(1)
        ));
        let (second_token, second_deadline) = discovery
            .auto_connect_retry_wake()
            .expect("backoff wake scheduled");
        assert_ne!(second_token, first_token);
        assert!(second_deadline < first_deadline);
        assert!(!discovery.clear_auto_connect_retry_wake(first_token));
        assert!(discovery.clear_auto_connect_retry_wake(second_token));
        let (third_token, third_deadline) = discovery
            .auto_connect_retry_wake()
            .expect("cleared wake can be scheduled again");
        assert_ne!(third_token, second_token);
        assert_eq!(third_deadline, second_deadline);
    }

    #[test]
    fn auto_connect_permanent_failure_requires_topology_or_manual_reset() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        let mut discovery = discovery_for(vec![attached.clone()]);
        let start = Instant::now();
        assert!(matches!(
            discovery.update_auto_connect_at(CameraAvailability::default(), start),
            AutoConnectDecision::Connect(_)
        ));
        let generation = discovery
            .connecting_auto_connect_generation()
            .expect("camera discovery test operation");
        assert!(discovery.record_auto_connect_failure(
            generation,
            AutoConnectFailureClass::Permanent,
            start
        ));
        assert_eq!(discovery.retry_deadline(), None);
        assert!(matches!(
            discovery.reconciliation_connection(),
            CameraConnection::Failed { .. }
        ));
        assert_eq!(
            discovery.update_auto_connect_at(
                CameraAvailability::default(),
                start + Duration::from_secs(60)
            ),
            AutoConnectDecision::Idle
        );
        discovery.reset_auto_connect_attempt();
        assert!(matches!(
            discovery.update_auto_connect_at(
                CameraAvailability::default(),
                start + Duration::from_secs(60)
            ),
            AutoConnectDecision::Connect(_)
        ));
        discovery.mark_active_identity(attached.identity());
        assert_eq!(discovery.connecting_auto_connect_generation(), None);
        assert_eq!(
            discovery.update_auto_connect_at(
                CameraAvailability::default(),
                start + Duration::from_secs(61)
            ),
            AutoConnectDecision::Idle
        );
    }

    #[test]
    fn auto_connect_settled_camera_failure_enters_backoff_and_retries() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        let mut discovery = discovery_for(vec![attached.clone()]);
        let start = Instant::now();
        assert!(matches!(
            discovery.update_auto_connect_at(CameraAvailability::default(), start),
            AutoConnectDecision::Connect(_)
        ));
        let generation = discovery
            .connecting_auto_connect_generation()
            .expect("camera discovery test operation");
        assert!(discovery.record_auto_connect_connected(generation));
        assert_eq!(discovery.connecting_auto_connect_generation(), None);
        let tracking_generation = discovery
            .auto_connect_failure_tracking_generation()
            .expect("settled generation");
        assert!(tracking_generation > generation);
        assert!(!discovery.record_auto_connect_failure(
            generation,
            AutoConnectFailureClass::Transient,
            start + Duration::from_secs(1)
        ));
        assert!(discovery.record_auto_connect_failure(
            tracking_generation,
            AutoConnectFailureClass::Transient,
            start + Duration::from_secs(1)
        ));
        let (_, retry_at) = discovery.retry_deadline().expect("retry scheduled");
        assert_eq!(
            retry_at,
            start + Duration::from_secs(1) + Duration::from_millis(100)
        );
        assert_eq!(
            discovery.update_auto_connect_at(CameraAvailability::default(), retry_at),
            AutoConnectDecision::Connect(attached)
        );
    }

    #[test]
    fn auto_connect_transient_retry_reschedules_when_busy_at_deadline() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        let mut discovery = discovery_for(vec![attached.clone()]);
        let start = Instant::now();
        assert!(matches!(
            discovery.update_auto_connect_at(CameraAvailability::default(), start),
            AutoConnectDecision::Connect(_)
        ));
        let generation = discovery
            .connecting_auto_connect_generation()
            .expect("camera discovery test operation");
        assert!(discovery.record_auto_connect_failure(
            generation,
            AutoConnectFailureClass::Transient,
            start
        ));
        let (_, first_deadline) = discovery.retry_deadline().expect("retry failure");
        assert_eq!(
            discovery.update_auto_connect_at(CameraAvailability::PreviewSession, first_deadline),
            AutoConnectDecision::Idle
        );
        let (_, rescheduled) = discovery.retry_deadline().expect("retry rescheduled");
        assert_eq!(rescheduled, first_deadline + Duration::from_millis(200));
        assert_eq!(
            discovery.update_auto_connect_at(CameraAvailability::default(), rescheduled),
            AutoConnectDecision::Connect(attached)
        );
    }

    #[test]
    fn mark_connected_resets_attempt_generation_and_failure_count() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        let mut discovery = discovery_for(vec![attached.clone()]);
        let start = Instant::now();
        assert!(matches!(
            discovery.update_auto_connect_at(CameraAvailability::default(), start),
            AutoConnectDecision::Connect(_)
        ));
        let failed_generation = discovery
            .connecting_auto_connect_generation()
            .expect("camera discovery test operation");
        assert!(discovery.record_auto_connect_failure(
            failed_generation,
            AutoConnectFailureClass::Transient,
            start
        ));
        assert!(!discovery.record_auto_connect_failure(
            failed_generation,
            AutoConnectFailureClass::Transient,
            start
        ));
        discovery.mark_active_identity(attached.identity());
        let fresh_generation = discovery
            .auto_connect_failure_tracking_generation()
            .expect("settled generation");
        assert!(fresh_generation > failed_generation);
        assert!(!discovery.record_auto_connect_failure(
            failed_generation,
            AutoConnectFailureClass::Transient,
            start
        ));
        let failed_at = start + Duration::from_secs(1);
        assert!(discovery.record_auto_connect_failure(
            fresh_generation,
            AutoConnectFailureClass::Transient,
            failed_at
        ));
        let (_, retry_at) = discovery.retry_deadline().expect("retry scheduled");
        assert_eq!(retry_at, failed_at + Duration::from_millis(100));
    }

    #[test]
    fn ambiguity_is_fail_closed_and_resolves_only_with_fresh_typed_candidates() {
        let first = camera("First Camera", Some("SN-1"), true);
        let second = camera("Second Camera", Some("SN-2"), true);
        let mut discovery = discovery_for(vec![first.clone(), second.clone()]);
        let now = Instant::now();
        assert_eq!(
            discovery.update_auto_connect_at(CameraAvailability::default(), now),
            AutoConnectDecision::Multiple { supported_count: 2 }
        );
        let (generation, candidates) = discovery
            .ambiguous_candidates()
            .expect("core reconciler reports ambiguity");
        assert_eq!(candidates.len(), 2);
        assert_eq!(
            discovery.resolve_camera_ambiguity(
                ReconcileGeneration::from_sequence(generation.sequence() + 1),
                candidates[0].clone(),
                now
            ),
            Err(CameraAmbiguityResolutionError::StaleGeneration {
                expected: generation,
                actual: ReconcileGeneration::from_sequence(generation.sequence() + 1),
            })
        );
        let unknown_identity = core_identity_from_camera(&camera("Unknown", Some("SN-9"), true));
        assert_eq!(
            discovery.resolve_camera_ambiguity(generation, unknown_identity.clone(), now),
            Err(CameraAmbiguityResolutionError::UnknownCandidate(
                unknown_identity
            ))
        );
        assert_eq!(
            discovery.resolve_camera_ambiguity(generation, candidates[0].clone(), now),
            Ok(CameraReconcileAction::Open {
                generation,
                identity: candidates[0].clone(),
            })
        );
        assert!(matches!(
            discovery.reconciliation_connection(),
            CameraConnection::Opening { identity, .. } if *identity == candidates[0]
        ));
        assert_eq!(
            discovery.update_auto_connect_at(CameraAvailability::default(), now),
            AutoConnectDecision::Connect(first)
        );
        assert_eq!(
            discovery.resolve_camera_ambiguity(generation, core_identity_from_camera(&second), now),
            Err(CameraAmbiguityResolutionError::NotAmbiguous)
        );
    }

    #[test]
    fn adapter_reconcile_state_matches_core_reconciler_actions_and_deadlines() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        let mut discovery = discovery_for(vec![attached.clone()]);
        let start = Instant::now();
        let mapped = core_enumerated_camera(&attached);
        let identity = core_identity_from_camera(&attached);
        let mut core = CameraReconciler::new();
        let CameraReconcileAction::Enumerate { generation } =
            core.trigger(CameraReconcileTrigger::Startup, MonoTime::ZERO)
        else {
            panic!("startup must enumerate");
        };
        let open = core.complete_probe(
            generation,
            CameraProbeOutcome::Enumerated(vec![mapped.clone()]),
            MonoTime::ZERO,
            "fixture",
        );
        assert!(matches!(open, CameraReconcileAction::Open { .. }));
        assert_eq!(discovery.reconciliation_connection(), core.connection());
        assert_eq!(
            discovery.update_auto_connect_at(CameraAvailability::default(), start),
            AutoConnectDecision::Connect(attached.clone())
        );
        let connecting = discovery
            .connecting_auto_connect_generation()
            .expect("camera discovery test operation");
        let mono_start = discovery.mono_time(start);
        let trigger = core.trigger(CameraReconcileTrigger::Startup, mono_start);
        assert!(matches!(trigger, CameraReconcileAction::Enumerate { .. }));
        let pending = core
            .pending_probe()
            .expect("camera discovery test operation");
        let retry_action = core.complete_probe(
            pending,
            CameraProbeOutcome::OpenFailed {
                identity: identity.clone(),
                failure: CameraOpenFailure::new(
                    CoreCameraOpenErrorKind::Busy,
                    "camera connection attempt failed",
                ),
            },
            mono_start,
            "fixture",
        );
        assert!(matches!(
            retry_action,
            CameraReconcileAction::RetryScheduled { .. }
        ));
        assert!(discovery.record_auto_connect_failure(
            connecting,
            AutoConnectFailureClass::Transient,
            start
        ));
        assert_eq!(discovery.reconciliation_connection(), core.connection());
        let CameraConnection::RetryWait { retry_at, .. } = core.connection().clone() else {
            panic!("transient failure must schedule retry");
        };
        assert_eq!(
            discovery.auto_connect_retry_deadline(),
            Some(discovery.instant_from_mono(retry_at))
        );
        let retry_deadline = discovery
            .auto_connect_retry_deadline()
            .expect("camera discovery test operation");
        let mono_retry = discovery.mono_time(retry_deadline);
        let action = core.trigger(CameraReconcileTrigger::RetryDeadline, mono_retry);
        assert!(matches!(action, CameraReconcileAction::Enumerate { .. }));
        let pending = core
            .pending_probe()
            .expect("camera discovery test operation");
        let open = core.complete_probe(
            pending,
            CameraProbeOutcome::Enumerated(vec![mapped]),
            mono_retry,
            "fixture",
        );
        assert!(matches!(open, CameraReconcileAction::Open { .. }));
        assert_eq!(
            discovery.update_auto_connect_at(CameraAvailability::default(), retry_deadline),
            AutoConnectDecision::Connect(attached.clone())
        );
        assert_eq!(discovery.reconciliation_connection(), core.connection());
        let connecting = discovery
            .connecting_auto_connect_generation()
            .expect("camera discovery test operation");
        assert!(discovery.record_auto_connect_connected(connecting));
        let direct = core.trigger(CameraReconcileTrigger::Startup, mono_retry);
        assert!(matches!(direct, CameraReconcileAction::Enumerate { .. }));
        let pending = core
            .pending_probe()
            .expect("camera discovery test operation");
        let _ = core.complete_probe(
            pending,
            CameraProbeOutcome::OpenSucceeded {
                identity: identity.clone(),
            },
            mono_retry,
            "fixture",
        );
        assert_eq!(discovery.reconciliation_connection(), core.connection());
        assert!(matches!(
            discovery.reconciliation_connection(),
            CameraConnection::Open { .. }
        ));
        let revalidation = discovery.mono_time(retry_deadline + Duration::from_secs(1));
        let closed = core.trigger(CameraReconcileTrigger::HotplugDetach, revalidation);
        assert!(matches!(closed, CameraReconcileAction::CloseCurrent { .. }));
        let adapter_closed = discovery.reconcile_topology_trigger(
            CameraReconcileTrigger::HotplugDetach,
            retry_deadline + Duration::from_secs(1),
        );
        assert!(matches!(
            adapter_closed,
            CameraReconcileAction::CloseCurrent { .. }
        ));
        assert_eq!(discovery.reconciliation_connection(), core.connection());
        assert_eq!(discovery.reserved_core_probe, core.pending_probe());
        assert!(matches!(
            discovery.reconciliation_connection(),
            CameraConnection::Discovering { .. }
        ));
    }

    #[test]
    fn discovery_probes_are_serialized_and_stale_generations_are_rejected() {
        let mut discovery = CameraDiscovery::new(Arc::new(FixedSource(Vec::new())));
        let (first_generation, first_origin) = discovery
            .begin_probe(CameraDiscoveryOrigin::Startup)
            .expect("first probe starts");
        assert_eq!(first_origin, CameraDiscoveryOrigin::Startup);
        assert!(
            discovery
                .begin_probe(CameraDiscoveryOrigin::UsbEvent)
                .is_none()
        );
        let (second_generation, second_origin) = discovery
            .next_probe_after_finish()
            .expect("queued probe remains serialized");
        assert_eq!(second_origin, CameraDiscoveryOrigin::UsbEvent);
        assert!(second_generation > first_generation);
        assert!(!discovery.finish(first_generation, Ok(Vec::new())));
        assert!(discovery.state().is_searching());
        assert!(discovery.finish(second_generation, Ok(Vec::new())));
        assert_eq!(discovery.state(), &CameraDiscoveryState::NotFound);
        assert_eq!(discovery.next_probe_after_finish(), None);
    }

    #[test]
    fn discovery_probe_bursts_coalesce_to_the_latest_trigger() {
        let mut discovery = CameraDiscovery::new(Arc::new(FixedSource(Vec::new())));
        let (_, _) = discovery
            .begin_probe(CameraDiscoveryOrigin::Startup)
            .expect("initial probe");
        assert!(
            discovery
                .begin_probe(CameraDiscoveryOrigin::UsbEvent)
                .is_none()
        );
        let older_pending = discovery.pending_probe;
        assert!(
            discovery
                .begin_probe(CameraDiscoveryOrigin::Manual)
                .is_none()
        );
        assert_ne!(discovery.pending_probe, older_pending);
        let (generation, origin) = discovery
            .next_probe_after_finish()
            .expect("camera discovery test operation");
        assert_eq!(origin, CameraDiscoveryOrigin::Manual);
        assert!(discovery.finish(generation, Ok(Vec::new())));
    }

    #[test]
    fn manual_probe_is_not_downgraded_by_an_inflight_usb_event() {
        let mut discovery = CameraDiscovery::new(Arc::new(FixedSource(Vec::new())));
        let (manual_generation, manual_origin) = discovery
            .begin_probe(CameraDiscoveryOrigin::Manual)
            .expect("manual probe starts");
        assert_eq!(manual_origin, CameraDiscoveryOrigin::Manual);
        assert!(
            discovery
                .begin_probe(CameraDiscoveryOrigin::UsbEvent)
                .is_none()
        );
        let (follow_up_generation, follow_up_origin) = discovery
            .next_probe_after_finish()
            .expect("follow-up probe");
        assert_eq!(follow_up_origin, CameraDiscoveryOrigin::Manual);
        assert!(follow_up_generation > manual_generation);
        assert!(!discovery.finish(manual_generation, Ok(Vec::new())));
        assert!(discovery.finish(follow_up_generation, Ok(Vec::new())));
    }

    #[test]
    fn discovery_labels_use_catalog_names_and_serials() {
        let state = detected(vec![camera("Workshop Camera", Some("SN-42"), true)]);
        assert_eq!(
            state.hardware_state(),
            ui_design::CameraHardwareState::Detected
        );
        assert!(state.hardware_label().contains("Workshop Camera"));
        assert!(!state.hardware_label().contains("disconnected"));
        assert!(!state.hardware_label().contains("EVK"));
        assert!(state.hardware_detail().contains("serial SN-42"));

        let unsupported = detected(vec![camera("Other Camera", None, false)]);
        assert_eq!(
            unsupported.hardware_state(),
            ui_design::CameraHardwareState::Unsupported
        );
        assert!(unsupported.hardware_label().contains("not supported"));
        assert!(unsupported.hardware_detail().contains("No camera adapter"));
    }
}
