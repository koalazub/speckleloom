use crate::ui_design;
use native_camera::{
    CameraCatalog, CameraDiscoveryError, CameraIdentity, CameraSerial, DiscoveredCamera,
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
}

const AUTO_CONNECT_RETRY_BASE_MS: u64 = 500;
const AUTO_CONNECT_RETRY_MAX_MS: u64 = 8_000;
const AUTO_CONNECT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

fn auto_connect_retry_delay(failures: u32) -> Duration {
    let exponent = failures.saturating_sub(1).min(4);
    let milliseconds = AUTO_CONNECT_RETRY_BASE_MS
        .saturating_mul(1_u64 << exponent)
        .min(AUTO_CONNECT_RETRY_MAX_MS);
    Duration::from_millis(milliseconds)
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
                    cameras
                        .first()
                        .map(camera_identity_detail)
                        .unwrap_or_default()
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

#[derive(Clone, Debug)]
struct AutoConnectAttempt {
    identity: CameraIdentity,
    generation: u64,
}

#[derive(Clone, Debug, Default)]
enum AutoConnectState {
    #[default]
    Idle,
    Prompted(CameraAttachNotice),
    Connecting {
        attempt: AutoConnectAttempt,
        failures: u32,
        deadline: Instant,
    },
    Backoff {
        attempt: AutoConnectAttempt,
        failures: u32,
        failure_class: AutoConnectFailureClass,
        retry_at: Option<Instant>,
    },
    Settled {
        attempt: AutoConnectAttempt,
        failures: u32,
    },
}

enum AutoConnectStep {
    Idle,
    RetryLater {
        deadline: Instant,
    },
    Connect {
        identity: CameraIdentity,
        failures: u32,
    },
    Prompt(CameraAttachNotice),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScheduledAutoConnectWake {
    token: u64,
    generation: u64,
    deadline: Instant,
}

#[derive(Clone, Debug, Default)]
pub struct CameraAutoConnect {
    state: AutoConnectState,
    next_generation: u64,
    next_wake_token: u64,
    scheduled_wake: Option<ScheduledAutoConnectWake>,
}

impl CameraAutoConnect {
    pub fn prompt(&self) -> Option<&CameraAttachNotice> {
        match &self.state {
            AutoConnectState::Prompted(notice) => Some(notice),
            AutoConnectState::Idle
            | AutoConnectState::Connecting { .. }
            | AutoConnectState::Backoff { .. }
            | AutoConnectState::Settled { .. } => None,
        }
    }

    fn attempted(&self) -> Option<&CameraIdentity> {
        match &self.state {
            AutoConnectState::Idle | AutoConnectState::Prompted(_) => None,
            AutoConnectState::Connecting { attempt, .. }
            | AutoConnectState::Backoff { attempt, .. }
            | AutoConnectState::Settled { attempt, .. } => Some(&attempt.identity),
        }
    }

    fn next_attempt(&mut self, identity: CameraIdentity) -> AutoConnectAttempt {
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        AutoConnectAttempt {
            identity,
            generation: self.next_generation,
        }
    }

    #[cfg(test)]
    pub fn update(
        &mut self,
        state: &CameraDiscoveryState,
        availability: CameraAvailability,
    ) -> AutoConnectDecision {
        self.update_at(state, availability, Instant::now())
    }

    pub fn update_at(
        &mut self,
        state: &CameraDiscoveryState,
        availability: CameraAvailability,
        now: Instant,
    ) -> AutoConnectDecision {
        match state {
            CameraDiscoveryState::Unknown | CameraDiscoveryState::Searching => {
                return AutoConnectDecision::Idle;
            }
            CameraDiscoveryState::Failed(_) => {
                if matches!(self.state, AutoConnectState::Prompted(_)) {
                    self.state = AutoConnectState::Idle;
                }
                return AutoConnectDecision::Idle;
            }
            CameraDiscoveryState::NotFound => {
                self.reset();
                return AutoConnectDecision::Idle;
            }
            CameraDiscoveryState::Detected(_) => {}
        }
        let supported = state.supported_cameras();
        if supported.is_empty() {
            self.reset();
            return AutoConnectDecision::Idle;
        }
        if supported.len() > 1 {
            self.reset();
            return AutoConnectDecision::Multiple {
                supported_count: supported.len(),
            };
        }
        let camera = supported[0].clone();
        let identity = camera.identity();
        if self
            .attempted()
            .is_some_and(|attempted| *attempted != identity)
        {
            self.reset();
        }
        if let AutoConnectState::Connecting {
            attempt,
            failures,
            deadline,
        } = &self.state
            && attempt.identity == identity
            && now >= *deadline
        {
            let attempt = attempt.clone();
            let failures = failures.saturating_add(1);
            self.state = AutoConnectState::Backoff {
                attempt,
                failures,
                failure_class: AutoConnectFailureClass::Transient,
                retry_at: Some(now + auto_connect_retry_delay(failures)),
            };
            self.scheduled_wake = None;
        }
        let step = match &self.state {
            AutoConnectState::Connecting { attempt, .. } if attempt.identity == identity => {
                AutoConnectStep::Idle
            }
            AutoConnectState::Settled { attempt, .. } if attempt.identity == identity => {
                AutoConnectStep::Idle
            }
            AutoConnectState::Backoff {
                attempt,
                failures,
                failure_class,
                retry_at,
            } if attempt.identity == identity => match failure_class {
                AutoConnectFailureClass::Permanent => AutoConnectStep::Idle,
                AutoConnectFailureClass::Transient => match retry_at {
                    Some(deadline) if now < *deadline => AutoConnectStep::Idle,
                    None => AutoConnectStep::Idle,
                    Some(_) => {
                        if availability.busy_reason(CameraConnectScope::Auto).is_some() {
                            AutoConnectStep::RetryLater {
                                deadline: now + auto_connect_retry_delay(*failures),
                            }
                        } else {
                            AutoConnectStep::Connect {
                                identity: identity.clone(),
                                failures: *failures,
                            }
                        }
                    }
                },
            },
            AutoConnectState::Idle
            | AutoConnectState::Prompted(_)
            | AutoConnectState::Connecting { .. }
            | AutoConnectState::Backoff { .. }
            | AutoConnectState::Settled { .. } => {
                if let Some(reason) = availability.busy_reason(CameraConnectScope::Auto) {
                    AutoConnectStep::Prompt(CameraAttachNotice {
                        camera: camera.clone(),
                        reason,
                    })
                } else {
                    AutoConnectStep::Connect {
                        identity,
                        failures: 0,
                    }
                }
            }
        };
        match step {
            AutoConnectStep::Idle => AutoConnectDecision::Idle,
            AutoConnectStep::RetryLater { deadline } => {
                if let AutoConnectState::Backoff { retry_at, .. } = &mut self.state {
                    *retry_at = Some(deadline);
                }
                self.scheduled_wake = None;
                AutoConnectDecision::Idle
            }
            AutoConnectStep::Prompt(notice) => {
                self.state = AutoConnectState::Prompted(notice.clone());
                self.scheduled_wake = None;
                AutoConnectDecision::Prompt(notice)
            }
            AutoConnectStep::Connect { identity, failures } => {
                let attempt = self.next_attempt(identity);
                self.scheduled_wake = None;
                self.state = AutoConnectState::Connecting {
                    attempt,
                    failures,
                    deadline: now + AUTO_CONNECT_CONNECT_TIMEOUT,
                };
                AutoConnectDecision::Connect(camera)
            }
        }
    }

    pub fn record_connected(&mut self, generation: u64) -> bool {
        let update = match &self.state {
            AutoConnectState::Connecting { attempt, .. } if attempt.generation == generation => {
                Some(AutoConnectAttempt {
                    identity: attempt.identity.clone(),
                    generation: attempt.generation,
                })
            }
            _ => None,
        };
        let Some(attempt) = update else {
            return false;
        };
        self.state = AutoConnectState::Settled {
            attempt,
            failures: 0,
        };
        self.scheduled_wake = None;
        true
    }

    pub fn record_failure(
        &mut self,
        generation: u64,
        failure_class: AutoConnectFailureClass,
        now: Instant,
    ) -> bool {
        let update = match &self.state {
            AutoConnectState::Connecting {
                attempt, failures, ..
            }
            | AutoConnectState::Settled { attempt, failures }
                if attempt.generation == generation =>
            {
                Some((
                    AutoConnectAttempt {
                        identity: attempt.identity.clone(),
                        generation: attempt.generation,
                    },
                    failures.saturating_add(1),
                ))
            }
            _ => None,
        };
        let Some((attempt, failures)) = update else {
            return false;
        };
        let retry_at = match failure_class {
            AutoConnectFailureClass::Transient => Some(now + auto_connect_retry_delay(failures)),
            AutoConnectFailureClass::Permanent => None,
        };
        self.state = AutoConnectState::Backoff {
            attempt,
            failures,
            failure_class,
            retry_at,
        };
        self.scheduled_wake = None;
        true
    }

    pub fn connecting_generation(&self) -> Option<u64> {
        match &self.state {
            AutoConnectState::Connecting { attempt, .. } => Some(attempt.generation),
            AutoConnectState::Idle
            | AutoConnectState::Prompted(_)
            | AutoConnectState::Backoff { .. }
            | AutoConnectState::Settled { .. } => None,
        }
    }

    pub fn failure_tracking_generation(&self) -> Option<u64> {
        match &self.state {
            AutoConnectState::Connecting { attempt, .. }
            | AutoConnectState::Settled { attempt, .. } => Some(attempt.generation),
            AutoConnectState::Idle
            | AutoConnectState::Prompted(_)
            | AutoConnectState::Backoff { .. } => None,
        }
    }

    pub fn retry_deadline(&self) -> Option<(u64, Instant)> {
        match &self.state {
            AutoConnectState::Connecting {
                attempt, deadline, ..
            } => Some((attempt.generation, *deadline)),
            AutoConnectState::Backoff {
                attempt,
                retry_at: Some(retry_at),
                ..
            } => Some((attempt.generation, *retry_at)),
            AutoConnectState::Idle
            | AutoConnectState::Prompted(_)
            | AutoConnectState::Backoff { retry_at: None, .. }
            | AutoConnectState::Settled { .. } => None,
        }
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

    pub fn mark_connected(&mut self, identity: CameraIdentity) {
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        self.state = AutoConnectState::Settled {
            attempt: AutoConnectAttempt {
                identity,
                generation: self.next_generation,
            },
            failures: 0,
        };
        self.scheduled_wake = None;
    }

    pub fn reset(&mut self) {
        self.state = AutoConnectState::Idle;
        self.scheduled_wake = None;
    }

    fn reset_for_topology_change(&mut self, now: Instant) {
        if let AutoConnectState::Connecting { deadline, .. } = &self.state {
            if now >= *deadline {
                self.reset();
            }
            return;
        }
        if matches!(self.state, AutoConnectState::Settled { .. }) {
            return;
        }
        self.reset();
    }

    pub fn clear(&mut self) {
        self.reset();
    }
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
    auto_connect: CameraAutoConnect,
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
            auto_connect: CameraAutoConnect::default(),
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
        self.probe_in_flight = true;
        self.running_probe_origin = Some(origin);
        Some((generation, origin))
    }

    pub fn next_probe_after_finish(&mut self) -> Option<(u64, CameraDiscoveryOrigin)> {
        self.running_probe_origin = None;
        if let Some((generation, origin)) = self.pending_probe.take() {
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
        true
    }

    pub fn cancel(&mut self) {
        let last_generation = self.lifecycle.last_generation().saturating_add(1);
        self.lifecycle = DiscoveryLifecycle::Cancelled { last_generation };
        self.state_revision = self.state_revision.wrapping_add(1);
        self.pending_probe = None;
        self.running_probe_origin = None;
        self.auto_connect.clear();
    }

    pub fn auto_connect_prompt(&self) -> Option<&CameraAttachNotice> {
        self.auto_connect.prompt()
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
        self.auto_connect.update_at(&state, availability, now)
    }

    pub fn mark_active_identity(&mut self, identity: CameraIdentity) {
        self.auto_connect.mark_connected(identity);
    }

    pub fn reset_auto_connect_attempt(&mut self) {
        self.auto_connect.reset();
    }

    pub fn reset_auto_connect_for_topology_change(&mut self, now: Instant) {
        self.auto_connect.reset_for_topology_change(now);
    }

    pub fn connecting_auto_connect_generation(&self) -> Option<u64> {
        self.auto_connect.connecting_generation()
    }

    pub fn auto_connect_failure_tracking_generation(&self) -> Option<u64> {
        self.auto_connect.failure_tracking_generation()
    }

    pub fn record_auto_connect_connected(&mut self, generation: u64) -> bool {
        self.auto_connect.record_connected(generation)
    }

    pub fn record_auto_connect_failure(
        &mut self,
        generation: u64,
        failure_class: AutoConnectFailureClass,
        now: Instant,
    ) -> bool {
        self.auto_connect
            .record_failure(generation, failure_class, now)
    }

    #[cfg(test)]
    pub fn auto_connect_retry_deadline(&self) -> Option<Instant> {
        self.auto_connect
            .retry_deadline()
            .map(|(_, deadline)| deadline)
    }

    pub fn auto_connect_retry_wake(&mut self) -> Option<(u64, Instant)> {
        self.auto_connect.unscheduled_retry_wake()
    }

    pub fn clear_auto_connect_retry_wake(&mut self, token: u64) -> bool {
        self.auto_connect.clear_retry_wake(token)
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
            let message = decision.status_message().unwrap();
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
                .unwrap()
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
                .unwrap()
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

    #[test]
    fn auto_connect_starts_once_and_waits_for_a_new_attach_identity() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        let mut auto_connect = CameraAutoConnect::default();
        assert_eq!(
            auto_connect.update(
                &detected(vec![attached.clone()]),
                CameraAvailability::default()
            ),
            AutoConnectDecision::Connect(attached.clone())
        );
        assert_eq!(
            auto_connect.update(&detected(vec![attached]), CameraAvailability::default()),
            AutoConnectDecision::Idle
        );
        assert_eq!(
            auto_connect.update(
                &CameraDiscoveryState::NotFound,
                CameraAvailability::default()
            ),
            AutoConnectDecision::Idle
        );
        let replacement = camera("Replacement Camera", Some("SN-2"), true);
        assert_eq!(
            auto_connect.update(
                &detected(vec![replacement.clone()]),
                CameraAvailability::default()
            ),
            AutoConnectDecision::Connect(replacement)
        );
        assert_eq!(
            auto_connect.update(
                &detected(vec![camera("Imaging Camera", Some("SN-1"), true)]),
                CameraAvailability::default()
            ),
            AutoConnectDecision::Connect(camera("Imaging Camera", Some("SN-1"), true))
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
            let mut auto_connect = CameraAutoConnect::default();
            let decision = auto_connect.update(&detected(vec![attached.clone()]), availability);
            let AutoConnectDecision::Prompt(notice) = decision else {
                panic!("expected prompt for {reason:?}");
            };
            assert_eq!(notice.reason, reason);
            assert_eq!(notice.label(), "Camera detected");
            assert!(notice.description().contains("Imaging Camera"));
            assert_eq!(auto_connect.prompt(), Some(&notice));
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
        let mut auto_connect = CameraAutoConnect::default();
        assert!(matches!(
            auto_connect.update(
                &detected(vec![attached.clone()]),
                CameraAvailability::PreviewSession
            ),
            AutoConnectDecision::Prompt(_)
        ));
        assert_eq!(
            auto_connect.update(
                &detected(vec![attached.clone()]),
                CameraAvailability::default()
            ),
            AutoConnectDecision::Connect(attached)
        );
    }

    #[test]
    fn detach_clears_the_auto_connect_identity() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        let mut auto_connect = CameraAutoConnect::default();
        assert!(matches!(
            auto_connect.update(
                &detected(vec![attached.clone()]),
                CameraAvailability::default()
            ),
            AutoConnectDecision::Connect(_)
        ));
        assert_eq!(
            auto_connect.update(
                &CameraDiscoveryState::NotFound,
                CameraAvailability::default()
            ),
            AutoConnectDecision::Idle
        );
        assert_eq!(
            auto_connect.update(
                &detected(vec![camera("Imaging Camera", Some("SN-1"), false)]),
                CameraAvailability::default()
            ),
            AutoConnectDecision::Idle
        );
        assert_eq!(
            auto_connect.update(&detected(vec![attached]), CameraAvailability::default()),
            AutoConnectDecision::Connect(camera("Imaging Camera", Some("SN-1"), true))
        );
    }

    #[test]
    fn transient_discovery_keeps_the_auto_connect_identity() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        let mut auto_connect = CameraAutoConnect::default();
        assert!(matches!(
            auto_connect.update(
                &detected(vec![attached.clone()]),
                CameraAvailability::default()
            ),
            AutoConnectDecision::Connect(_)
        ));
        assert_eq!(
            auto_connect.update(
                &CameraDiscoveryState::Searching,
                CameraAvailability::default()
            ),
            AutoConnectDecision::Idle
        );
        assert_eq!(auto_connect.attempted(), Some(&attached.identity()));
        assert_eq!(
            auto_connect.update(
                &CameraDiscoveryState::Failed("USB enumeration failed".into()),
                CameraAvailability::default()
            ),
            AutoConnectDecision::Idle
        );
        assert_eq!(auto_connect.attempted(), Some(&attached.identity()));
        assert_eq!(
            auto_connect.update(&detected(vec![attached]), CameraAvailability::default()),
            AutoConnectDecision::Idle
        );
    }

    #[test]
    fn multiple_supported_cameras_are_never_auto_connected() {
        let mut auto_connect = CameraAutoConnect::default();
        assert_eq!(
            auto_connect.update(
                &detected(vec![
                    camera("First Camera", Some("SN-1"), true),
                    camera("Second Camera", Some("SN-2"), true),
                ]),
                CameraAvailability::default()
            ),
            AutoConnectDecision::Multiple { supported_count: 2 }
        );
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
        let mut auto_connect = CameraAutoConnect::default();
        let start = Instant::now();
        assert_eq!(
            auto_connect.update_at(
                &detected(vec![attached.clone()]),
                CameraAvailability::default(),
                start
            ),
            AutoConnectDecision::Connect(attached.clone())
        );
        let first_generation = auto_connect
            .connecting_generation()
            .expect("connecting attempt generation");
        assert_eq!(
            auto_connect.update_at(
                &detected(vec![attached.clone()]),
                CameraAvailability::default(),
                start
            ),
            AutoConnectDecision::Idle
        );
        assert!(auto_connect.record_failure(
            first_generation,
            AutoConnectFailureClass::Transient,
            start
        ));
        let (generation, retry_at) = auto_connect
            .retry_deadline()
            .expect("transient failure schedules retry");
        assert_eq!(generation, first_generation);
        assert!(retry_at > start);
        assert_eq!(
            auto_connect.update_at(
                &detected(vec![attached.clone()]),
                CameraAvailability::default(),
                retry_at - Duration::from_millis(1)
            ),
            AutoConnectDecision::Idle
        );
        assert_eq!(
            auto_connect.update_at(
                &detected(vec![attached.clone()]),
                CameraAvailability::default(),
                retry_at
            ),
            AutoConnectDecision::Connect(attached.clone())
        );
        let second_generation = auto_connect
            .connecting_generation()
            .expect("retry generation");
        assert!(second_generation > first_generation);
        assert!(
            !auto_connect.record_failure(
                first_generation,
                AutoConnectFailureClass::Transient,
                retry_at
            ),
            "stale failure from the prior generation must be rejected"
        );
    }

    #[test]
    fn auto_connect_connecting_attempt_times_out_into_transient_backoff() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        let mut auto_connect = CameraAutoConnect::default();
        let start = Instant::now();
        assert_eq!(
            auto_connect.update_at(
                &detected(vec![attached.clone()]),
                CameraAvailability::default(),
                start
            ),
            AutoConnectDecision::Connect(attached.clone())
        );
        let generation = auto_connect.connecting_generation().unwrap();
        let (scheduled_generation, deadline) = auto_connect
            .retry_deadline()
            .expect("connecting attempt schedules its timeout wake");
        assert_eq!(scheduled_generation, generation);
        assert_eq!(deadline, start + AUTO_CONNECT_CONNECT_TIMEOUT);
        assert_eq!(
            auto_connect.update_at(
                &detected(vec![attached.clone()]),
                CameraAvailability::default(),
                deadline - Duration::from_millis(1)
            ),
            AutoConnectDecision::Idle
        );
        assert_eq!(
            auto_connect.update_at(
                &detected(vec![attached.clone()]),
                CameraAvailability::default(),
                deadline
            ),
            AutoConnectDecision::Idle
        );
        let (retry_generation, retry_at) = auto_connect
            .retry_deadline()
            .expect("timed-out connection backs off for retry");
        assert_eq!(retry_generation, generation);
        assert!(retry_at > deadline);
        assert_eq!(
            auto_connect.update_at(
                &detected(vec![attached.clone()]),
                CameraAvailability::default(),
                retry_at
            ),
            AutoConnectDecision::Connect(attached)
        );
        assert!(auto_connect.connecting_generation().unwrap() > generation);
    }

    #[test]
    fn topology_change_clears_expired_connecting_attempt_but_preserves_live_attempt() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        let mut auto_connect = CameraAutoConnect::default();
        let start = Instant::now();
        assert!(matches!(
            auto_connect.update_at(
                &detected(vec![attached.clone()]),
                CameraAvailability::default(),
                start
            ),
            AutoConnectDecision::Connect(_)
        ));
        let first_generation = auto_connect.connecting_generation().unwrap();
        auto_connect.reset_for_topology_change(start + Duration::from_secs(1));
        assert_eq!(auto_connect.connecting_generation(), Some(first_generation));
        auto_connect.reset_for_topology_change(start + AUTO_CONNECT_CONNECT_TIMEOUT);
        assert_eq!(auto_connect.connecting_generation(), None);
        assert_eq!(
            auto_connect.update_at(
                &detected(vec![attached.clone()]),
                CameraAvailability::default(),
                start + AUTO_CONNECT_CONNECT_TIMEOUT
            ),
            AutoConnectDecision::Connect(attached.clone())
        );
        let second_generation = auto_connect.connecting_generation().unwrap();
        assert!(second_generation > first_generation);
        assert!(auto_connect.record_connected(second_generation));
        auto_connect.reset_for_topology_change(start + Duration::from_secs(60));
        assert_eq!(
            auto_connect.failure_tracking_generation(),
            Some(second_generation)
        );
        assert_eq!(
            auto_connect.update_at(
                &detected(vec![attached]),
                CameraAvailability::default(),
                start + Duration::from_secs(60)
            ),
            AutoConnectDecision::Idle
        );
    }

    #[test]
    fn auto_connect_wake_tokens_isolate_stale_callbacks_and_reschedule_new_deadlines() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        let mut auto_connect = CameraAutoConnect::default();
        let start = Instant::now();
        assert!(matches!(
            auto_connect.update_at(
                &detected(vec![attached.clone()]),
                CameraAvailability::default(),
                start
            ),
            AutoConnectDecision::Connect(_)
        ));
        let first_deadline = start + AUTO_CONNECT_CONNECT_TIMEOUT;
        let (first_token, scheduled_deadline) = auto_connect
            .unscheduled_retry_wake()
            .expect("connecting wake scheduled");
        assert_eq!(scheduled_deadline, first_deadline);
        assert!(auto_connect.unscheduled_retry_wake().is_none());
        let generation = auto_connect.connecting_generation().unwrap();
        assert!(auto_connect.record_failure(
            generation,
            AutoConnectFailureClass::Transient,
            start + Duration::from_secs(1)
        ));
        let (second_token, second_deadline) = auto_connect
            .unscheduled_retry_wake()
            .expect("backoff wake scheduled");
        assert_ne!(second_token, first_token);
        assert!(second_deadline < first_deadline);
        assert!(!auto_connect.clear_retry_wake(first_token));
        assert!(auto_connect.clear_retry_wake(second_token));
        let (third_token, third_deadline) = auto_connect
            .unscheduled_retry_wake()
            .expect("cleared wake can be scheduled again");
        assert_ne!(third_token, second_token);
        assert_eq!(third_deadline, second_deadline);
    }

    #[test]
    fn auto_connect_permanent_failure_requires_topology_or_manual_reset() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        let mut auto_connect = CameraAutoConnect::default();
        let start = Instant::now();
        assert!(matches!(
            auto_connect.update_at(
                &detected(vec![attached.clone()]),
                CameraAvailability::default(),
                start
            ),
            AutoConnectDecision::Connect(_)
        ));
        let generation = auto_connect.connecting_generation().unwrap();
        assert!(auto_connect.record_failure(generation, AutoConnectFailureClass::Permanent, start));
        assert_eq!(auto_connect.retry_deadline(), None);
        assert_eq!(
            auto_connect.update_at(
                &detected(vec![attached.clone()]),
                CameraAvailability::default(),
                start + Duration::from_secs(60)
            ),
            AutoConnectDecision::Idle
        );
        auto_connect.reset();
        assert!(matches!(
            auto_connect.update_at(
                &detected(vec![attached.clone()]),
                CameraAvailability::default(),
                start + Duration::from_secs(60)
            ),
            AutoConnectDecision::Connect(_)
        ));
        auto_connect.mark_connected(attached.identity());
        assert_eq!(auto_connect.connecting_generation(), None);
        assert_eq!(
            auto_connect.update_at(
                &detected(vec![attached]),
                CameraAvailability::default(),
                start + Duration::from_secs(61)
            ),
            AutoConnectDecision::Idle
        );
    }

    #[test]
    fn auto_connect_settled_camera_failure_enters_backoff_and_retries() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        let mut auto_connect = CameraAutoConnect::default();
        let start = Instant::now();
        assert!(matches!(
            auto_connect.update_at(
                &detected(vec![attached.clone()]),
                CameraAvailability::default(),
                start
            ),
            AutoConnectDecision::Connect(_)
        ));
        let generation = auto_connect.connecting_generation().unwrap();
        assert!(auto_connect.record_connected(generation));
        assert_eq!(auto_connect.connecting_generation(), None);
        assert_eq!(auto_connect.failure_tracking_generation(), Some(generation));
        assert!(auto_connect.record_failure(
            generation,
            AutoConnectFailureClass::Transient,
            start + Duration::from_secs(1)
        ));
        let (_, retry_at) = auto_connect.retry_deadline().expect("retry scheduled");
        assert_eq!(
            auto_connect.update_at(
                &detected(vec![attached.clone()]),
                CameraAvailability::default(),
                retry_at
            ),
            AutoConnectDecision::Connect(attached)
        );
    }

    #[test]
    fn auto_connect_transient_retry_reschedules_when_busy_at_deadline() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        let mut auto_connect = CameraAutoConnect::default();
        let start = Instant::now();
        assert!(matches!(
            auto_connect.update_at(
                &detected(vec![attached.clone()]),
                CameraAvailability::default(),
                start
            ),
            AutoConnectDecision::Connect(_)
        ));
        let generation = auto_connect.connecting_generation().unwrap();
        assert!(auto_connect.record_failure(generation, AutoConnectFailureClass::Transient, start));
        let (_, first_deadline) = auto_connect.retry_deadline().expect("retry failure");
        assert_eq!(
            auto_connect.update_at(
                &detected(vec![attached.clone()]),
                CameraAvailability::PreviewSession,
                first_deadline
            ),
            AutoConnectDecision::Idle
        );
        let (_, rescheduled) = auto_connect.retry_deadline().expect("retry rescheduled");
        assert!(rescheduled > first_deadline);
        assert_eq!(
            auto_connect.update_at(
                &detected(vec![attached.clone()]),
                CameraAvailability::default(),
                rescheduled
            ),
            AutoConnectDecision::Connect(attached)
        );
    }

    #[test]
    fn mark_connected_resets_attempt_generation_and_failure_count() {
        let attached = camera("Imaging Camera", Some("SN-1"), true);
        let mut auto_connect = CameraAutoConnect::default();
        let start = Instant::now();
        assert!(matches!(
            auto_connect.update_at(
                &detected(vec![attached.clone()]),
                CameraAvailability::default(),
                start
            ),
            AutoConnectDecision::Connect(_)
        ));
        let failed_generation = auto_connect.connecting_generation().unwrap();
        assert!(auto_connect.record_failure(
            failed_generation,
            AutoConnectFailureClass::Transient,
            start
        ));
        assert!(!auto_connect.record_failure(
            failed_generation,
            AutoConnectFailureClass::Transient,
            start
        ));
        auto_connect.mark_connected(attached.identity());
        let fresh_generation = auto_connect
            .failure_tracking_generation()
            .expect("settled generation");
        assert!(fresh_generation > failed_generation);
        assert!(!auto_connect.record_failure(
            failed_generation,
            AutoConnectFailureClass::Transient,
            start
        ));
        let failed_at = start + Duration::from_secs(1);
        assert!(auto_connect.record_failure(
            fresh_generation,
            AutoConnectFailureClass::Transient,
            failed_at
        ));
        let (_, retry_at) = auto_connect.retry_deadline().expect("retry scheduled");
        assert_eq!(retry_at, failed_at + Duration::from_millis(500));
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
        let (generation, origin) = discovery.next_probe_after_finish().unwrap();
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
