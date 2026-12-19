use std::collections::VecDeque;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use app_service_core::ServiceCommand;
use app_service_core::bridge::BridgeReadTool;
use capture_protocol_core::Source;
use serde::{Deserialize, Serialize};

use super::discovery::{CameraDiscoverySnapshot, CameraDiscoveryStatus, CameraUsbSpeed};
use super::error::AgentBridgeError;
use super::supervisor::{PreviewFrameHandle, SupervisorSnapshot};
use super::wake::{WakeNotify, lock_unpoisoned};

pub const MAX_AGENT_MESSAGE_BYTES: usize = 1024 * 1024;
pub const MAX_PENDING_AGENT_REQUESTS: usize = 32;
const STALE_AFTER_MS: u64 = 2000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentDiscoveryState {
    Unknown,
    Searching,
    Detected,
    NotFound,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentUsbSpeed {
    Unknown,
    Low,
    Full,
    High,
    Super,
    SuperPlus,
}

impl From<CameraUsbSpeed> for AgentUsbSpeed {
    fn from(speed: CameraUsbSpeed) -> Self {
        match speed {
            CameraUsbSpeed::Unknown => Self::Unknown,
            CameraUsbSpeed::Low => Self::Low,
            CameraUsbSpeed::Full => Self::Full,
            CameraUsbSpeed::High => Self::High,
            CameraUsbSpeed::Super => Self::Super,
            CameraUsbSpeed::SuperPlus => Self::SuperPlus,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCachedCamera {
    pub display_name: String,
    pub serial: Option<String>,
    pub usb_speed: AgentUsbSpeed,
    pub supported: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCachedDiscovery {
    pub state: AgentDiscoveryState,
    pub error: Option<String>,
    pub cameras: Vec<AgentCachedCamera>,
    pub supported_count: usize,
    pub unsupported_count: usize,
}

impl AgentCachedDiscovery {
    pub fn from_snapshot(snapshot: &CameraDiscoverySnapshot) -> Self {
        let (state, error, cameras) = match &snapshot.status {
            CameraDiscoveryStatus::Unknown => (AgentDiscoveryState::Unknown, None, Vec::new()),
            CameraDiscoveryStatus::Searching => (AgentDiscoveryState::Searching, None, Vec::new()),
            CameraDiscoveryStatus::Detected(candidates) => (
                AgentDiscoveryState::Detected,
                None,
                candidates
                    .iter()
                    .map(|candidate| AgentCachedCamera {
                        display_name: candidate.display_name.clone(),
                        serial: candidate.serial.clone(),
                        usb_speed: candidate.speed.into(),
                        supported: candidate.supported,
                    })
                    .collect(),
            ),
            CameraDiscoveryStatus::NotFound => (AgentDiscoveryState::NotFound, None, Vec::new()),
            CameraDiscoveryStatus::Failed(message) => (
                AgentDiscoveryState::Failed,
                Some(message.clone()),
                Vec::new(),
            ),
        };
        let supported_count = cameras.iter().filter(|camera| camera.supported).count();
        let unsupported_count = cameras.len().saturating_sub(supported_count);
        Self {
            state,
            error,
            cameras,
            supported_count,
            unsupported_count,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPaintEvidence {
    pub painted_sequence: u64,
    pub painted_sensor_clock_us: u64,
    pub positive_count: u64,
    pub negative_count: u64,
    pub digest: u64,
}

impl AgentPaintEvidence {
    pub fn new(
        painted_sequence: u64,
        painted_sensor_clock_us: u64,
        positive_count: u64,
        negative_count: u64,
    ) -> Self {
        Self {
            painted_sequence,
            painted_sensor_clock_us,
            positive_count,
            negative_count,
            digest: paint_digest(
                painted_sequence,
                painted_sensor_clock_us,
                positive_count,
                negative_count,
            ),
        }
    }

    pub fn from_frame(frame: &PreviewFrameHandle) -> Self {
        Self::new(
            frame.sequence,
            frame.sensor_clock_us,
            frame.positive_count,
            frame.negative_count,
        )
    }
}

pub fn paint_digest(
    painted_sequence: u64,
    painted_sensor_clock_us: u64,
    positive_count: u64,
    negative_count: u64,
) -> u64 {
    let mut digest = 14_695_981_039_346_656_037_u64;
    for value in [
        painted_sequence,
        painted_sensor_clock_us,
        positive_count,
        negative_count,
    ] {
        for byte in value.to_le_bytes() {
            digest ^= u64::from(byte);
            digest = digest.wrapping_mul(1_099_511_628_211);
        }
    }
    digest
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentAppSection {
    pub phase: String,
    pub source: Option<String>,
    pub message: String,
    pub session_generation: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentAcquisitionSection {
    pub diagnostic_sequence: Option<u64>,
    pub session_generation: Option<u64>,
    pub sensor_clock_us: Option<u64>,
    pub total_events: Option<u64>,
    pub total_rate_hz: Option<f64>,
    pub backlog: Option<u32>,
    pub dropped_packets: Option<u64>,
    pub driver_status_available: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRecordingSection {
    pub phase: Option<String>,
    pub path: Option<String>,
    pub finalized: bool,
    pub bytes_written: Option<u64>,
    pub events_written: Option<u64>,
    pub triggers_written: Option<u64>,
    pub raw_evidence_path: Option<String>,
    pub raw_evidence_finalized: bool,
    pub derived_mcap_finalized: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentPreviewSection {
    pub sequence: Option<u64>,
    pub paused: Option<bool>,
    pub fps: Option<f64>,
    pub accumulation_ms: Option<u32>,
    pub latest_frame_sequence: Option<u64>,
    pub latest_frame_sensor_clock_us: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentVisualizationSection {
    pub phase: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPiezoSection {
    pub available: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentConfigurationSection {
    pub revision: u64,
    pub capabilities_available: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSessionError {
    pub category: String,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRecentDiagnostics {
    pub session_errors: Vec<AgentSessionError>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentReplaySection {
    pub ready: bool,
    pub generation: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHotPixelSection {
    pub available: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentBenchSection {
    pub available: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentSnapshot {
    pub app: AgentAppSection,
    pub acquisition: AgentAcquisitionSection,
    pub recording: AgentRecordingSection,
    pub preview: AgentPreviewSection,
    pub visualization: AgentVisualizationSection,
    pub piezo: AgentPiezoSection,
    pub configuration: AgentConfigurationSection,
    pub recent_diagnostics: AgentRecentDiagnostics,
    pub replay: AgentReplaySection,
    pub hot_pixel: AgentHotPixelSection,
    pub bench: AgentBenchSection,
    pub discovery: Option<AgentCachedDiscovery>,
    pub paint: Option<AgentPaintEvidence>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentSnapshotEnvelope {
    pub bridge_sequence: u64,
    pub harvested_wall_clock_unix_ms: u64,
    pub snapshot_age_ms: u64,
    pub stale: bool,
    pub diagnostic_sequence: Option<u64>,
    pub session_generation: Option<u64>,
    pub sensor_clock_us: Option<u64>,
    pub snapshot: AgentSnapshot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentReadTool {
    Snapshot,
    Acquisition,
    Recording,
    Preview,
    Piezo,
    Discovery,
    Configuration,
    RecentDiagnostics,
    Replay,
    HotPixel,
}

impl AgentReadTool {
    pub fn from_core(tool: BridgeReadTool) -> Self {
        match tool {
            BridgeReadTool::Snapshot => Self::Snapshot,
            BridgeReadTool::Acquisition => Self::Acquisition,
            BridgeReadTool::Recording => Self::Recording,
            BridgeReadTool::Preview => Self::Preview,
            BridgeReadTool::Piezo => Self::Piezo,
            BridgeReadTool::Discovery => Self::Discovery,
            BridgeReadTool::Configuration => Self::Configuration,
            BridgeReadTool::RecentDiagnostics => Self::RecentDiagnostics,
            BridgeReadTool::Replay => Self::Replay,
            BridgeReadTool::HotPixel => Self::HotPixel,
        }
    }

    pub fn core_tool(self) -> BridgeReadTool {
        match self {
            Self::Snapshot => BridgeReadTool::Snapshot,
            Self::Acquisition => BridgeReadTool::Acquisition,
            Self::Recording => BridgeReadTool::Recording,
            Self::Preview => BridgeReadTool::Preview,
            Self::Piezo => BridgeReadTool::Piezo,
            Self::Discovery => BridgeReadTool::Discovery,
            Self::Configuration => BridgeReadTool::Configuration,
            Self::RecentDiagnostics => BridgeReadTool::RecentDiagnostics,
            Self::Replay => BridgeReadTool::Replay,
            Self::HotPixel => BridgeReadTool::HotPixel,
        }
    }

    pub fn tool_name(self) -> &'static str {
        self.core_tool().name()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentCommand {
    PausePreview,
    ResumePreview,
    StartRerunStream,
    StopRerunStream,
    StartRecording,
    StopRecording,
}

impl AgentCommand {
    pub fn from_core(command: ServiceCommand) -> Self {
        match command {
            ServiceCommand::PausePreview => Self::PausePreview,
            ServiceCommand::ResumePreview => Self::ResumePreview,
            ServiceCommand::StartRerunStream => Self::StartRerunStream,
            ServiceCommand::StopRerunStream => Self::StopRerunStream,
            ServiceCommand::StartRecording => Self::StartRecording,
            ServiceCommand::StopRecording => Self::StopRecording,
        }
    }

    pub fn to_core(self) -> ServiceCommand {
        match self {
            Self::PausePreview => ServiceCommand::PausePreview,
            Self::ResumePreview => ServiceCommand::ResumePreview,
            Self::StartRerunStream => ServiceCommand::StartRerunStream,
            Self::StopRerunStream => ServiceCommand::StopRerunStream,
            Self::StartRecording => ServiceCommand::StartRecording,
            Self::StopRecording => ServiceCommand::StopRecording,
        }
    }

    pub fn tool_name(self) -> &'static str {
        self.to_core().tool_name()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCommandOutcome {
    pub command: AgentCommand,
    pub accepted: bool,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentWireMessage {
    Request {
        id: u64,
        tool: AgentReadTool,
    },
    Command {
        id: u64,
        command: AgentCommand,
        #[serde(default)]
        destination: Option<String>,
    },
    Response {
        id: u64,
        result: Box<Result<AgentSnapshotEnvelope, String>>,
    },
    CommandResult {
        id: u64,
        outcome: AgentCommandOutcome,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiagnosticReading {
    Unavailable,
    Sequence(u64),
}

impl DiagnosticReading {
    fn from_option(sequence: Option<u64>) -> Self {
        sequence.map_or(Self::Unavailable, Self::Sequence)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiagnosticCursor {
    Unpublished,
    Single(DiagnosticReading),
    Compared {
        previous: DiagnosticReading,
        latest: DiagnosticReading,
    },
}

impl Default for DiagnosticCursor {
    fn default() -> Self {
        Self::Unpublished
    }
}

impl DiagnosticCursor {
    fn record(&mut self, reading: DiagnosticReading) {
        *self = match *self {
            Self::Unpublished => Self::Single(reading),
            Self::Single(previous)
            | Self::Compared {
                latest: previous, ..
            } => Self::Compared {
                previous,
                latest: reading,
            },
        };
    }

    fn repeated(self) -> bool {
        matches!(
            self,
            Self::Compared { previous, latest } if previous == latest
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct StaleTracker {
    cursor: DiagnosticCursor,
}

impl StaleTracker {
    fn record(&mut self, sequence: Option<u64>) {
        self.cursor.record(DiagnosticReading::from_option(sequence));
    }

    fn repeated(self) -> bool {
        self.cursor.repeated()
    }
}

#[derive(Clone, Debug)]
struct PublishedSnapshot {
    bridge_sequence: u64,
    harvested_wall_clock_unix_ms: u64,
    diagnostic_sequence: Option<u64>,
    session_generation: Option<u64>,
    sensor_clock_us: Option<u64>,
    snapshot: AgentSnapshot,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentRequestKind {
    Read {
        tool: AgentReadTool,
    },
    Command {
        command: ServiceCommand,
        destination: Option<String>,
    },
}

pub struct AgentPendingRequest {
    id: u64,
    kind: AgentRequestKind,
    responder: SyncSender<String>,
    shared: Arc<AgentShared>,
}

impl AgentPendingRequest {
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn kind(&self) -> &AgentRequestKind {
        &self.kind
    }

    pub fn respond(self, payload: String) -> bool {
        match self.responder.send(payload) {
            Ok(()) => true,
            Err(_) => {
                let mut inner = lock_unpoisoned(&self.shared.inner);
                inner.dropped_replies = inner.dropped_replies.saturating_add(1);
                false
            }
        }
    }
}

struct AgentInner {
    publication: Option<PublishedSnapshot>,
    stale_tracker: StaleTracker,
    pending: VecDeque<AgentPendingRequest>,
    next_bridge_sequence: u64,
    active: bool,
    stop: bool,
    socket_path: Option<PathBuf>,
    fault: Option<String>,
    dropped_replies: u64,
    rejected_requests: u64,
}

struct AgentShared {
    inner: Mutex<AgentInner>,
    wake: Arc<WakeNotify>,
}

pub struct AgentBridge {
    shared: Arc<AgentShared>,
    wake: Arc<WakeNotify>,
}

impl AgentBridge {
    pub fn new(wake: Arc<WakeNotify>) -> Self {
        Self {
            shared: Arc::new(AgentShared {
                inner: Mutex::new(AgentInner {
                    publication: None,
                    stale_tracker: StaleTracker::default(),
                    pending: VecDeque::with_capacity(MAX_PENDING_AGENT_REQUESTS),
                    next_bridge_sequence: 1,
                    active: false,
                    stop: false,
                    socket_path: None,
                    fault: None,
                    dropped_replies: 0,
                    rejected_requests: 0,
                }),
                wake: Arc::clone(&wake),
            }),
            wake,
        }
    }

    pub fn publish_at(
        &self,
        supervisor: &SupervisorSnapshot,
        discovery: Option<AgentCachedDiscovery>,
        paint: Option<AgentPaintEvidence>,
        now_unix_ms: u64,
    ) {
        let snapshot = build_agent_snapshot(supervisor, discovery, paint);
        let diagnostic_sequence = snapshot_diagnostic_sequence(supervisor);
        let session_generation =
            (supervisor.session_generation != 0).then_some(supervisor.session_generation);
        let sensor_clock_us = supervisor
            .diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.acquisition.sensor_clock_us)
            .or_else(|| {
                supervisor
                    .latest_frame
                    .as_ref()
                    .map(|frame| frame.sensor_clock_us)
            });
        let mut inner = lock_unpoisoned(&self.shared.inner);
        let bridge_sequence = inner.next_bridge_sequence;
        inner.next_bridge_sequence = inner.next_bridge_sequence.wrapping_add(1).max(1);
        inner.stale_tracker.record(diagnostic_sequence);
        inner.publication = Some(PublishedSnapshot {
            bridge_sequence,
            harvested_wall_clock_unix_ms: now_unix_ms,
            diagnostic_sequence,
            session_generation,
            sensor_clock_us,
            snapshot,
        });
    }

    pub fn envelope_at(&self, now_unix_ms: u64) -> Option<AgentSnapshotEnvelope> {
        let inner = lock_unpoisoned(&self.shared.inner);
        let publication = inner.publication.as_ref()?;
        let snapshot_age_ms = now_unix_ms.saturating_sub(publication.harvested_wall_clock_unix_ms);
        let stale = inner.stale_tracker.repeated() || snapshot_age_ms > STALE_AFTER_MS;
        Some(AgentSnapshotEnvelope {
            bridge_sequence: publication.bridge_sequence,
            harvested_wall_clock_unix_ms: publication.harvested_wall_clock_unix_ms,
            snapshot_age_ms,
            stale,
            diagnostic_sequence: publication.diagnostic_sequence,
            session_generation: publication.session_generation,
            sensor_clock_us: publication.sensor_clock_us,
            snapshot: publication.snapshot.clone(),
        })
    }

    pub fn publish_now(
        &self,
        supervisor: &SupervisorSnapshot,
        discovery: Option<AgentCachedDiscovery>,
        paint: Option<AgentPaintEvidence>,
    ) -> Option<AgentSnapshotEnvelope> {
        let now = now_unix_ms();
        self.publish_at(supervisor, discovery, paint, now);
        self.envelope_at(now)
    }

    pub fn is_active(&self) -> bool {
        let inner = lock_unpoisoned(&self.shared.inner);
        inner.active && !inner.stop
    }

    pub fn fault(&self) -> Option<String> {
        lock_unpoisoned(&self.shared.inner).fault.clone()
    }

    pub fn dropped_replies(&self) -> u64 {
        lock_unpoisoned(&self.shared.inner).dropped_replies
    }

    pub fn rejected_requests(&self) -> u64 {
        lock_unpoisoned(&self.shared.inner).rejected_requests
    }

    pub fn start(&mut self, socket_path: PathBuf) -> Result<(), AgentBridgeError> {
        if socket_path.as_os_str().is_empty() {
            return Err(AgentBridgeError::EmptySocketPath);
        }
        {
            let mut inner = lock_unpoisoned(&self.shared.inner);
            if inner.active {
                return Err(AgentBridgeError::AlreadyRunning);
            }
            inner.active = true;
            inner.stop = false;
            inner.socket_path = Some(socket_path.clone());
            inner.fault = None;
        }
        let shared = Arc::clone(&self.shared);
        let spawn = thread::Builder::new()
            .name("rune-agent-bridge-listener".to_owned())
            .spawn(move || run_agent_listener(shared, socket_path));
        if let Err(source) = spawn {
            let mut inner = lock_unpoisoned(&self.shared.inner);
            inner.active = false;
            inner.fault = Some(format!("Could not start agent bridge listener: {source}"));
            return Err(AgentBridgeError::Io {
                operation: "spawn agent bridge listener",
                source,
            });
        }
        self.wake.wake();
        Ok(())
    }

    pub fn stop(&mut self) {
        let (pending, socket_path) = {
            let mut inner = lock_unpoisoned(&self.shared.inner);
            if !inner.active && inner.stop {
                return;
            }
            inner.stop = true;
            inner.active = false;
            let pending: Vec<AgentPendingRequest> = inner.pending.drain(..).collect();
            let socket_path = inner.socket_path.clone();
            (pending, socket_path)
        };
        for request in pending {
            match failure_payload(&request.kind, request.id(), "bridge stopped") {
                Ok(payload) => {
                    request.respond(payload);
                }
                Err(error) => {
                    let mut inner = lock_unpoisoned(&self.shared.inner);
                    if inner.fault.is_none() {
                        inner.fault = Some(error.to_string());
                    }
                }
            }
        }
        if let Some(path) = socket_path {
            let shared = Arc::clone(&self.shared);
            if let Err(source) = thread::Builder::new()
                .name("rune-agent-bridge-stop".to_owned())
                .spawn(move || {
                    if let Err(error) = UnixStream::connect(&path)
                        && !matches!(
                            error.kind(),
                            std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
                        )
                    {
                        let mut inner = lock_unpoisoned(&shared.inner);
                        inner.fault = Some(format!("agent bridge stop wake failed: {error}"));
                    }
                })
            {
                let mut inner = lock_unpoisoned(&self.shared.inner);
                inner.fault = Some(format!("agent bridge stop wake thread failed: {source}"));
            }
        }
        self.shared.wake.wake();
    }

    pub fn take_requests(&self) -> Vec<AgentPendingRequest> {
        let mut inner = lock_unpoisoned(&self.shared.inner);
        inner.pending.drain(..).collect()
    }

    #[cfg(test)]
    pub(super) fn enqueue_for_test(
        &self,
        id: u64,
        kind: AgentRequestKind,
    ) -> Result<mpsc::Receiver<String>, AgentBridgeError> {
        let (responder, receiver) = mpsc::sync_channel(1);
        enqueue_agent_request(&self.shared, id, kind, responder)?;
        Ok(receiver)
    }

    #[cfg(test)]
    pub(super) fn force_active_for_test(&self) {
        let mut inner = lock_unpoisoned(&self.shared.inner);
        inner.active = true;
        inner.stop = false;
    }
}

impl Drop for AgentBridge {
    fn drop(&mut self) {
        self.stop();
    }
}

fn snapshot_diagnostic_sequence(supervisor: &SupervisorSnapshot) -> Option<u64> {
    supervisor
        .diagnostics
        .as_ref()
        .map(|diagnostics| diagnostics.diagnostic_sequence)
}

fn source_name(source: Source) -> &'static str {
    match source {
        Source::Camera => "camera",
        Source::Synthetic => "synthetic",
        Source::Replay => "replay",
    }
}

fn recording_phase_name(phase: capture_protocol_core::wire::RecordingPhase) -> &'static str {
    use capture_protocol_core::wire::RecordingPhase;
    match phase {
        RecordingPhase::Idle => "idle",
        RecordingPhase::Starting => "starting",
        RecordingPhase::Recording => "recording",
        RecordingPhase::Flushing => "flushing",
        RecordingPhase::Completed => "completed",
        RecordingPhase::Failed => "failed",
    }
}

fn visualization_phase_name(
    phase: capture_protocol_core::wire::VisualizationPhase,
) -> &'static str {
    use capture_protocol_core::wire::VisualizationPhase;
    match phase {
        VisualizationPhase::Disabled => "disabled",
        VisualizationPhase::Connecting => "connecting",
        VisualizationPhase::Connected => "connected",
        VisualizationPhase::Failed => "failed",
    }
}

fn build_agent_snapshot(
    supervisor: &SupervisorSnapshot,
    discovery: Option<AgentCachedDiscovery>,
    paint: Option<AgentPaintEvidence>,
) -> AgentSnapshot {
    let diagnostics = supervisor.diagnostics.as_ref();
    let acquisition = match diagnostics {
        Some(diagnostics) => AgentAcquisitionSection {
            diagnostic_sequence: Some(diagnostics.diagnostic_sequence),
            session_generation: (diagnostics.session_generation != 0)
                .then_some(diagnostics.session_generation),
            sensor_clock_us: diagnostics.acquisition.sensor_clock_us,
            total_events: diagnostics.acquisition.total_events,
            total_rate_hz: diagnostics.acquisition.total_rate_hz,
            backlog: diagnostics.acquisition.backlog,
            dropped_packets: diagnostics.acquisition.dropped_packets,
            driver_status_available: diagnostics.acquisition.driver_status_available,
        },
        None => AgentAcquisitionSection {
            diagnostic_sequence: None,
            session_generation: None,
            sensor_clock_us: None,
            total_events: None,
            total_rate_hz: None,
            backlog: None,
            dropped_packets: None,
            driver_status_available: false,
        },
    };
    let recording = match diagnostics {
        Some(diagnostics) => AgentRecordingSection {
            phase: diagnostics
                .recording
                .phase
                .map(|phase| recording_phase_name(phase).to_owned()),
            path: diagnostics.recording.path.clone(),
            finalized: diagnostics.recording.finalized,
            bytes_written: diagnostics.recording.bytes_written,
            events_written: diagnostics.recording.events_written,
            triggers_written: diagnostics.recording.triggers_written,
            raw_evidence_path: diagnostics.recording.raw_evidence.path.clone(),
            raw_evidence_finalized: diagnostics.recording.raw_evidence.finalized,
            derived_mcap_finalized: diagnostics.recording.derived_mcap.finalized,
            error: diagnostics.recording.error.clone(),
        },
        None => AgentRecordingSection {
            phase: None,
            path: None,
            finalized: false,
            bytes_written: None,
            events_written: None,
            triggers_written: None,
            raw_evidence_path: None,
            raw_evidence_finalized: false,
            derived_mcap_finalized: false,
            error: None,
        },
    };
    let preview = match diagnostics {
        Some(diagnostics) => AgentPreviewSection {
            sequence: diagnostics.preview.sequence,
            paused: Some(diagnostics.preview.paused),
            fps: diagnostics.preview.fps,
            accumulation_ms: diagnostics.preview.accumulation_ms,
            latest_frame_sequence: supervisor.latest_frame.as_ref().map(|frame| frame.sequence),
            latest_frame_sensor_clock_us: supervisor
                .latest_frame
                .as_ref()
                .map(|frame| frame.sensor_clock_us),
        },
        None => AgentPreviewSection {
            sequence: None,
            paused: None,
            fps: None,
            accumulation_ms: None,
            latest_frame_sequence: supervisor.latest_frame.as_ref().map(|frame| frame.sequence),
            latest_frame_sensor_clock_us: supervisor
                .latest_frame
                .as_ref()
                .map(|frame| frame.sensor_clock_us),
        },
    };
    let visualization = match diagnostics {
        Some(diagnostics) => AgentVisualizationSection {
            phase: diagnostics
                .visualization
                .phase
                .map(|phase| visualization_phase_name(phase).to_owned()),
            error: diagnostics.visualization.error.clone(),
        },
        None => AgentVisualizationSection {
            phase: None,
            error: None,
        },
    };
    AgentSnapshot {
        app: AgentAppSection {
            phase: supervisor.phase.name().to_owned(),
            source: supervisor.source.map(source_name).map(str::to_owned),
            message: supervisor.message.clone(),
            session_generation: (supervisor.session_generation != 0)
                .then_some(supervisor.session_generation),
        },
        acquisition,
        recording,
        preview,
        visualization,
        piezo: AgentPiezoSection {
            available: supervisor.piezo_available,
        },
        configuration: AgentConfigurationSection {
            revision: supervisor.configuration_revision,
            capabilities_available: supervisor.device_capabilities_present,
        },
        recent_diagnostics: AgentRecentDiagnostics {
            session_errors: supervisor
                .session_errors
                .iter()
                .map(|error| AgentSessionError {
                    category: error.category.clone(),
                    message: error.message.clone(),
                })
                .collect(),
        },
        replay: AgentReplaySection {
            ready: supervisor.replay_ready_generation.is_some(),
            generation: supervisor.replay_ready_generation,
        },
        hot_pixel: AgentHotPixelSection {
            available: supervisor.device_capabilities_present,
        },
        bench: AgentBenchSection { available: false },
        discovery,
        paint,
    }
}

fn now_unix_ms() -> u64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
        Err(_) => 0,
    }
}

fn read_frame<R: Read>(reader: &mut R) -> Result<Vec<u8>, AgentBridgeError> {
    let mut prefix = [0_u8; 4];
    reader
        .read_exact(&mut prefix)
        .map_err(|source| AgentBridgeError::Io {
            operation: "read agent bridge frame header",
            source,
        })?;
    let length = u32::from_le_bytes(prefix) as usize;
    if length > MAX_AGENT_MESSAGE_BYTES {
        return Err(AgentBridgeError::FrameTooLarge {
            bytes: length,
            limit: MAX_AGENT_MESSAGE_BYTES,
        });
    }
    let mut payload = vec![0_u8; length];
    reader
        .read_exact(&mut payload)
        .map_err(|source| AgentBridgeError::Io {
            operation: "read agent bridge frame payload",
            source,
        })?;
    Ok(payload)
}

fn write_frame<W: Write>(writer: &mut W, payload: &[u8]) -> Result<(), AgentBridgeError> {
    if payload.len() > MAX_AGENT_MESSAGE_BYTES {
        return Err(AgentBridgeError::FrameTooLarge {
            bytes: payload.len(),
            limit: MAX_AGENT_MESSAGE_BYTES,
        });
    }
    let Ok(length) = u32::try_from(payload.len()) else {
        return Err(AgentBridgeError::FrameTooLarge {
            bytes: payload.len(),
            limit: MAX_AGENT_MESSAGE_BYTES,
        });
    };
    writer
        .write_all(&length.to_le_bytes())
        .and_then(|()| writer.write_all(payload))
        .and_then(|()| writer.flush())
        .map_err(|source| AgentBridgeError::Io {
            operation: "write agent bridge frame",
            source,
        })?;
    Ok(())
}

pub(super) fn serialize_wire(message: &AgentWireMessage) -> Result<String, AgentBridgeError> {
    serde_json::to_string(message).map_err(|source| AgentBridgeError::Encode { source })
}

pub(super) fn failure_payload(
    kind: &AgentRequestKind,
    id: u64,
    message: &str,
) -> Result<String, AgentBridgeError> {
    match kind {
        AgentRequestKind::Read { .. } => serialize_wire(&AgentWireMessage::Response {
            id,
            result: Box::new(Err(message.to_owned())),
        }),
        AgentRequestKind::Command { command, .. } => {
            serialize_wire(&AgentWireMessage::CommandResult {
                id,
                outcome: AgentCommandOutcome {
                    command: AgentCommand::from_core(*command),
                    accepted: false,
                    message: message.to_owned(),
                },
            })
        }
    }
}

fn record_encode_failure(shared: &Arc<AgentShared>, error: &AgentBridgeError) {
    let mut inner = lock_unpoisoned(&shared.inner);
    if inner.fault.is_none() {
        inner.fault = Some(error.to_string());
    }
}

fn write_failure_response<W: Write>(
    writer: &mut W,
    shared: &Arc<AgentShared>,
    kind: &AgentRequestKind,
    id: u64,
    message: &str,
) -> bool {
    match failure_payload(kind, id, message) {
        Ok(payload) => write_frame(writer, payload.as_bytes()).is_ok(),
        Err(error) => {
            record_encode_failure(shared, &error);
            false
        }
    }
}

fn fail_listener(shared: &Arc<AgentShared>, message: String) {
    {
        let mut inner = lock_unpoisoned(&shared.inner);
        inner.fault = Some(message);
        inner.active = false;
    }
    shared.wake.wake();
}

fn prepare_socket_path(path: &Path) -> Result<(), AgentBridgeError> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).map_err(|source| AgentBridgeError::Io {
            operation: "create agent bridge directory",
            source,
        })?;
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_socket() {
                fs::remove_file(path).map_err(|source| AgentBridgeError::Io {
                    operation: "remove stale agent bridge socket",
                    source,
                })?;
                Ok(())
            } else {
                Err(AgentBridgeError::Io {
                    operation: "inspect agent bridge socket path",
                    source: std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        "agent bridge path exists and is not a socket",
                    ),
                })
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(AgentBridgeError::Io {
            operation: "inspect agent bridge socket path",
            source,
        }),
    }
}

fn run_agent_listener(shared: Arc<AgentShared>, socket_path: PathBuf) {
    if let Err(error) = prepare_socket_path(&socket_path) {
        fail_listener(&shared, error.to_string());
        return;
    }
    let listener = match UnixListener::bind(&socket_path) {
        Ok(listener) => listener,
        Err(source) => {
            fail_listener(
                &shared,
                AgentBridgeError::Io {
                    operation: "bind agent bridge socket",
                    source,
                }
                .to_string(),
            );
            return;
        }
    };
    if let Err(source) = fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600)) {
        let mut message = AgentBridgeError::Io {
            operation: "set agent bridge socket permissions",
            source,
        }
        .to_string();
        match fs::remove_file(&socket_path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => message.push_str(&format!("; socket cleanup failed: {error}")),
        }
        fail_listener(&shared, message);
        return;
    }
    shared.wake.wake();
    loop {
        if lock_unpoisoned(&shared.inner).stop {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                if lock_unpoisoned(&shared.inner).stop {
                    break;
                }
                let connection_shared = Arc::clone(&shared);
                match thread::Builder::new()
                    .name("rune-agent-bridge-connection".to_owned())
                    .spawn(move || handle_agent_connection(stream, connection_shared))
                {
                    Ok(_handle) => {}
                    Err(source) => {
                        fail_listener(
                            &shared,
                            AgentBridgeError::Io {
                                operation: "spawn agent bridge connection",
                                source,
                            }
                            .to_string(),
                        );
                        break;
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(source) => {
                if lock_unpoisoned(&shared.inner).stop {
                    break;
                }
                fail_listener(
                    &shared,
                    AgentBridgeError::Io {
                        operation: "accept agent bridge connection",
                        source,
                    }
                    .to_string(),
                );
                break;
            }
        }
    }
    match fs::remove_file(&socket_path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => {
            let mut inner = lock_unpoisoned(&shared.inner);
            inner.fault = Some(
                AgentBridgeError::Io {
                    operation: "remove agent bridge socket",
                    source,
                }
                .to_string(),
            );
        }
    }
    {
        let mut inner = lock_unpoisoned(&shared.inner);
        inner.active = false;
    }
    shared.wake.wake();
}

fn handle_agent_connection(mut stream: UnixStream, shared: Arc<AgentShared>) {
    loop {
        if lock_unpoisoned(&shared.inner).stop {
            break;
        }
        let payload = match read_frame(&mut stream) {
            Ok(payload) => payload,
            Err(AgentBridgeError::Io { source, .. })
                if matches!(
                    source.kind(),
                    std::io::ErrorKind::UnexpectedEof
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::BrokenPipe
                        | std::io::ErrorKind::NotConnected
                ) =>
            {
                break;
            }
            Err(error) => {
                let kind = AgentRequestKind::Read {
                    tool: AgentReadTool::Snapshot,
                };
                if !write_failure_response(&mut stream, &shared, &kind, 0, &error.to_string()) {
                    break;
                }
                continue;
            }
        };
        let message: AgentWireMessage = match serde_json::from_slice(&payload) {
            Ok(message) => message,
            Err(error) => {
                let kind = AgentRequestKind::Read {
                    tool: AgentReadTool::Snapshot,
                };
                if !write_failure_response(
                    &mut stream,
                    &shared,
                    &kind,
                    0,
                    &format!("invalid agent bridge message: {error}"),
                ) {
                    break;
                }
                continue;
            }
        };
        let (id, kind) = match message {
            AgentWireMessage::Request { id, tool } => (id, AgentRequestKind::Read { tool }),
            AgentWireMessage::Command {
                id,
                command,
                destination,
            } => (
                id,
                AgentRequestKind::Command {
                    command: command.to_core(),
                    destination,
                },
            ),
            AgentWireMessage::Response { .. } | AgentWireMessage::CommandResult { .. } => break,
        };
        let (responder, receiver) = mpsc::sync_channel(1);
        if let Err(error) = enqueue_agent_request(&shared, id, kind.clone(), responder) {
            if !write_failure_response(&mut stream, &shared, &kind, id, &error.to_string()) {
                break;
            }
            continue;
        }
        match receiver.recv_timeout(REQUEST_TIMEOUT) {
            Ok(response) => {
                if write_frame(&mut stream, response.as_bytes()).is_err() {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let mut inner = lock_unpoisoned(&shared.inner);
                if let Some(position) = inner.pending.iter().position(|request| request.id == id) {
                    inner.pending.remove(position);
                }
                drop(inner);
                if !write_failure_response(
                    &mut stream,
                    &shared,
                    &kind,
                    id,
                    "agent bridge request timed out",
                ) {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn enqueue_agent_request(
    shared: &Arc<AgentShared>,
    id: u64,
    kind: AgentRequestKind,
    responder: SyncSender<String>,
) -> Result<(), AgentBridgeError> {
    let mut inner = lock_unpoisoned(&shared.inner);
    if inner.stop || !inner.active {
        return Err(AgentBridgeError::Closed);
    }
    if inner.pending.len() >= MAX_PENDING_AGENT_REQUESTS {
        inner.rejected_requests = inner.rejected_requests.saturating_add(1);
        return Err(AgentBridgeError::QueueFull);
    }
    inner.pending.push_back(AgentPendingRequest {
        id,
        kind,
        responder,
        shared: Arc::clone(shared),
    });
    drop(inner);
    shared.wake.wake();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        AgentBridge, AgentCachedDiscovery, AgentCommand, AgentCommandOutcome, AgentDiscoveryState,
        AgentPaintEvidence, AgentReadTool, AgentWireMessage, MAX_PENDING_AGENT_REQUESTS,
        paint_digest,
    };
    use crate::rune_app::bridge::discovery::{
        CameraCandidate, CameraDiscoveryCore, CameraDiscoverySnapshot, CameraDiscoveryStatus,
        CameraUsbSpeed,
    };
    use crate::rune_app::bridge::supervisor::{
        SupervisorPhase, SupervisorSnapshot, diagnostics_for_test,
    };
    use crate::rune_app::bridge::wake::WakeNotify;
    use app_service_core::ServiceCommand;
    use std::sync::Arc;

    #[test]
    fn wire_messages_round_trip_through_json() -> Result<(), String> {
        let request = AgentWireMessage::Request {
            id: 7,
            tool: AgentReadTool::Recording,
        };
        let encoded = serde_json::to_string(&request).map_err(|error| error.to_string())?;
        assert!(encoded.contains("\"kind\":\"request\""));
        let decoded: AgentWireMessage =
            serde_json::from_str(&encoded).map_err(|error| error.to_string())?;
        assert_eq!(decoded, request);
        let command = AgentWireMessage::Command {
            id: 8,
            command: AgentCommand::StartRecording,
            destination: Some("/tmp/trial".to_owned()),
        };
        let encoded = serde_json::to_string(&command).map_err(|error| error.to_string())?;
        let decoded: AgentWireMessage =
            serde_json::from_str(&encoded).map_err(|error| error.to_string())?;
        assert_eq!(decoded, command);
        let outcome = AgentWireMessage::CommandResult {
            id: 8,
            outcome: AgentCommandOutcome {
                command: AgentCommand::StartRecording,
                accepted: true,
                message: "accepted".to_owned(),
            },
        };
        let encoded = serde_json::to_string(&outcome).map_err(|error| error.to_string())?;
        let decoded: AgentWireMessage =
            serde_json::from_str(&encoded).map_err(|error| error.to_string())?;
        assert_eq!(decoded, outcome);
        assert_eq!(AgentReadTool::Recording.tool_name(), "get_recording_status");
        assert_eq!(
            AgentCommand::from_core(ServiceCommand::PausePreview).tool_name(),
            "pause_preview"
        );
        Ok(())
    }

    #[test]
    fn envelope_marks_age_and_repeated_diagnostic_sequence_stale()
    -> Result<(), Box<dyn std::error::Error>> {
        let wake = Arc::new(WakeNotify::new());
        let bridge = AgentBridge::new(wake);
        let mut supervisor = SupervisorSnapshot {
            phase: SupervisorPhase::Running,
            message: "Running".to_owned(),
            session_generation: 5,
            ..Default::default()
        };
        supervisor.diagnostics = Some(diagnostics_for_test(
            5,
            1,
            capture_protocol_core::wire::RecordingPhase::Idle,
        ));
        let paint = AgentPaintEvidence::new(3, 400, 2, 5);
        bridge.publish_at(&supervisor, None, Some(paint.clone()), 1_000);
        let fresh = bridge.envelope_at(1_500).expect("published envelope");
        assert!(!fresh.stale);
        assert_eq!(fresh.snapshot_age_ms, 500);
        assert_eq!(fresh.snapshot.paint.as_ref(), Some(&paint));
        assert_eq!(fresh.session_generation, Some(5));
        let stale = bridge.envelope_at(5_000).expect("published envelope");
        assert!(stale.stale);
        assert_eq!(stale.snapshot_age_ms, 4_000);
        bridge.publish_at(&supervisor, None, None, 5_000);
        let repeated = bridge.envelope_at(5_100).expect("published envelope");
        assert!(repeated.stale);
        assert_eq!(paint_digest(3, 400, 2, 5), paint.digest);
        let response = AgentWireMessage::Response {
            id: 19,
            result: Box::new(Ok(fresh.clone())),
        };
        let encoded = serde_json::to_string(&response)?;
        assert!(encoded.contains("\"kind\":\"response\""));
        assert!(encoded.contains("\"phase\":\"running\""));
        assert!(encoded.contains("\"session_generation\":5"));
        let decoded: AgentWireMessage = serde_json::from_str(&encoded)?;
        assert_eq!(decoded, response);
        Ok(())
    }

    #[test]
    fn discovery_cache_preserves_unknown_and_supported_counts() {
        let mut core = CameraDiscoveryCore::new();
        let generation = core.begin_search();
        let candidate = CameraCandidate {
            display_name: "EVK4 A".to_owned(),
            serial: Some("A".to_owned()),
            bus_number: 1,
            address: 2,
            speed: CameraUsbSpeed::Super,
            supported: true,
            provider: "prophesee".to_owned(),
            model: "evk4".to_owned(),
        };
        assert!(core.accept_result(generation, Ok(vec![candidate])));
        let cached = AgentCachedDiscovery::from_snapshot(core.snapshot());
        assert_eq!(cached.state, AgentDiscoveryState::Detected);
        assert_eq!(cached.supported_count, 1);
        assert_eq!(cached.unsupported_count, 0);
        assert_eq!(cached.cameras.len(), 1);
        let unknown = AgentCachedDiscovery::from_snapshot(&CameraDiscoverySnapshot {
            status: CameraDiscoveryStatus::Unknown,
            ..Default::default()
        });
        assert_eq!(unknown.state, AgentDiscoveryState::Unknown);
    }

    #[test]
    fn pending_requests_are_bounded_closed_on_stop_and_typed_outcomes_are_closed() {
        let wake = Arc::new(WakeNotify::new());
        let mut bridge = AgentBridge::new(wake);
        assert!(!bridge.is_active());
        let rejected = bridge.enqueue_for_test(
            1,
            super::AgentRequestKind::Read {
                tool: AgentReadTool::Snapshot,
            },
        );
        assert!(matches!(
            rejected,
            Err(crate::rune_app::bridge::error::AgentBridgeError::Closed)
        ));
        bridge.force_active_for_test();
        let receiver = bridge
            .enqueue_for_test(
                2,
                super::AgentRequestKind::Read {
                    tool: AgentReadTool::Snapshot,
                },
            )
            .expect("enqueue test request");
        assert!(receiver.try_recv().is_err());
        for id in 3..=(MAX_PENDING_AGENT_REQUESTS as u64 + 2) {
            let result = bridge.enqueue_for_test(
                id,
                super::AgentRequestKind::Read {
                    tool: AgentReadTool::Snapshot,
                },
            );
            if id <= MAX_PENDING_AGENT_REQUESTS as u64 + 1 {
                assert!(result.is_ok());
            } else {
                assert!(matches!(
                    result,
                    Err(crate::rune_app::bridge::error::AgentBridgeError::QueueFull)
                ));
            }
        }
        assert_eq!(bridge.rejected_requests(), 1);
        bridge.stop();
        let drain = bridge.take_requests();
        assert!(drain.is_empty());
        let snapshot = super::build_agent_snapshot(&SupervisorSnapshot::default(), None, None);
        assert_eq!(snapshot.app.phase, "idle");
    }
}
