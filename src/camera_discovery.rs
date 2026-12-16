use crate::ui_design;
use native_camera::{
    CameraCatalog, CameraDiscoveryError, CameraIdentity, CameraSerial, DiscoveredCamera,
};
use std::sync::Arc;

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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum AutoConnectState {
    #[default]
    Idle,
    Attempted(CameraIdentity),
    Prompted(CameraAttachNotice),
}

#[derive(Clone, Debug, Default)]
pub struct CameraAutoConnect {
    state: AutoConnectState,
}

impl CameraAutoConnect {
    pub fn prompt(&self) -> Option<&CameraAttachNotice> {
        match &self.state {
            AutoConnectState::Prompted(notice) => Some(notice),
            AutoConnectState::Idle | AutoConnectState::Attempted(_) => None,
        }
    }

    fn attempted(&self) -> Option<&CameraIdentity> {
        match &self.state {
            AutoConnectState::Attempted(identity) => Some(identity),
            AutoConnectState::Idle | AutoConnectState::Prompted(_) => None,
        }
    }

    pub fn update(
        &mut self,
        state: &CameraDiscoveryState,
        availability: CameraAvailability,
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
                self.state = AutoConnectState::Idle;
                return AutoConnectDecision::Idle;
            }
            CameraDiscoveryState::Detected(_) => {}
        }
        let supported = state.supported_cameras();
        if supported.is_empty() {
            self.state = AutoConnectState::Idle;
            return AutoConnectDecision::Idle;
        }
        if self.attempted().is_some_and(|attempted| {
            !supported
                .iter()
                .any(|camera| camera.identity() == *attempted)
        }) {
            self.state = AutoConnectState::Idle;
        }
        if supported.len() > 1 {
            if matches!(self.state, AutoConnectState::Prompted(_)) {
                self.state = AutoConnectState::Idle;
            }
            return AutoConnectDecision::Multiple {
                supported_count: supported.len(),
            };
        }
        let camera = supported[0].clone();
        if self.attempted() == Some(&camera.identity()) {
            self.state = AutoConnectState::Attempted(camera.identity());
            return AutoConnectDecision::Idle;
        }
        if let Some(reason) = availability.busy_reason(CameraConnectScope::Auto) {
            let notice = CameraAttachNotice { camera, reason };
            self.state = AutoConnectState::Prompted(notice.clone());
            return AutoConnectDecision::Prompt(notice);
        }
        self.state = AutoConnectState::Attempted(camera.identity());
        AutoConnectDecision::Connect(camera)
    }

    pub fn mark_connected(&mut self, identity: CameraIdentity) {
        self.state = AutoConnectState::Attempted(identity);
    }

    pub fn clear(&mut self) {
        self.state = AutoConnectState::Idle;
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
    auto_connect: CameraAutoConnect,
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
            auto_connect: CameraAutoConnect::default(),
        }
    }

    pub fn source(&self) -> Arc<dyn CameraDiscoverySource> {
        self.source.clone()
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
        let Some(generation) = self.lifecycle.last_generation().checked_add(1) else {
            self.lifecycle = DiscoveryLifecycle::Cancelled {
                last_generation: u64::MAX,
            };
            return u64::MAX;
        };
        self.lifecycle = DiscoveryLifecycle::Searching { generation };
        generation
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
        true
    }

    pub fn cancel(&mut self) {
        let last_generation = self.lifecycle.last_generation().saturating_add(1);
        self.lifecycle = DiscoveryLifecycle::Cancelled { last_generation };
        self.auto_connect.clear();
    }

    pub fn auto_connect_prompt(&self) -> Option<&CameraAttachNotice> {
        self.auto_connect.prompt()
    }

    pub fn update_auto_connect(&mut self, availability: CameraAvailability) -> AutoConnectDecision {
        let state = self.state().clone();
        self.auto_connect.update(&state, availability)
    }

    pub fn mark_active_identity(&mut self, identity: CameraIdentity) {
        self.auto_connect.mark_connected(identity);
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
