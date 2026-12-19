#[path = "command_queue.rs"]
mod command_queue;
#[path = "service.rs"]
mod service;
#[path = "state.rs"]
mod state;

pub(crate) use command_queue::BridgeCommandQueue;
pub(crate) use service::AgentBridge;

use crate::capture_protocol::{
    HotPixelBaselineReport, HotPixelProfileState, configuration::Evk4DeviceCapabilities, wire,
};
use crate::process_supervisor::{
    CompletionReason, HotPixelBaselineCancellationReason, HotPixelBaselineLifecycle,
    HotPixelCalibrationInvalidationReason, HotPixelCalibrationStatus,
    HotPixelCalibrationUnavailableReason, Phase, RecordingPreparationSnapshot,
    RecordingPreparationStage, Snapshot, Supervisor,
};
use crate::session_diagnostics::{DiagnosticKind, DiagnosticSeverity};
use app_service_core::bridge::BridgeReadTool;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub(crate) const MAX_BRIDGE_MESSAGE_BYTES: usize = 1_048_576;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgePhase {
    Idle,
    Starting,
    Running,
    Stopping,
    Completed,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeSource {
    Camera,
    Synthetic,
    Replay,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeCompletionReason {
    NaturalEnd,
    OperatorStop,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BridgeAppSnapshot {
    pub phase: BridgePhase,
    pub source: Option<BridgeSource>,
    pub camera_ready: bool,
    pub message: String,
    pub elapsed_s: f64,
    pub total_events: u64,
    pub output_bytes: u64,
    pub event_rate_hz: Option<f64>,
    pub completion_reason: Option<BridgeCompletionReason>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeEventWindowBucket {
    pub start_us: u64,
    pub total_events: u64,
    pub positive_events: u64,
    pub negative_events: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BridgeRepresentativeEventWindow {
    pub bucket_duration_us: u64,
    pub window_duration_us: u64,
    pub total_events: u64,
    pub positive_events: u64,
    pub negative_events: u64,
    pub total_rate_hz: f64,
    pub positive_rate_hz: f64,
    pub negative_rate_hz: f64,
    pub buckets: Vec<BridgeEventWindowBucket>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BridgeAcquisitionSnapshot {
    pub sensor_clock_us: Option<u64>,
    pub total_events: Option<u64>,
    pub positive_events: Option<u64>,
    pub negative_events: Option<u64>,
    pub total_rate_hz: Option<f64>,
    pub positive_rate_hz: Option<f64>,
    pub negative_rate_hz: Option<f64>,
    pub backlog: Option<u32>,
    pub dropped_packets: Option<u64>,
    pub dropped_packets_available: bool,
    pub delivery_latency_ms: Option<f64>,
    pub driver_status_available: bool,
    pub representative_window: Option<BridgeRepresentativeEventWindow>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeRecordingPhase {
    Idle,
    Starting,
    Recording,
    Flushing,
    Completed,
    Failed,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeRecordingOutcome {
    Unknown,
    Completed,
    FailedIncomplete,
    AbortedIncomplete,
    Rejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeRawEvidencePhase {
    Idle,
    Recording,
    Finalizing,
    Complete,
    Failed,
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BridgeRawEvidenceSnapshot {
    pub phase: Option<BridgeRawEvidencePhase>,
    pub path: Option<String>,
    pub bytes_written: Option<u64>,
    pub blocks_written: Option<u64>,
    pub blocks_admitted: Option<u64>,
    pub finalized: bool,
    pub error: Option<String>,
    pub error_category: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeDerivedMcapPhase {
    Idle,
    Live,
    LiveUnavailable,
    DerivingFromRaw,
    Complete,
    Unavailable,
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BridgeDerivedMcapSnapshot {
    pub phase: Option<BridgeDerivedMcapPhase>,
    pub path: Option<String>,
    pub events_written: Option<u64>,
    pub triggers_written: Option<u64>,
    pub bytes_written: Option<u64>,
    pub queue_bytes: Option<u64>,
    pub queue_high_water_bytes: Option<u64>,
    pub live_failures: Option<u64>,
    pub admission_failures: Option<u64>,
    pub recovery_attempts: u32,
    pub derivation_elapsed_ms: Option<u64>,
    pub finalized: bool,
    pub error: Option<String>,
    pub error_category: Option<String>,
    pub piezo_samples_written: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BridgeRecordingSnapshot {
    pub phase: Option<BridgeRecordingPhase>,
    pub path: Option<String>,
    pub bytes_written: Option<u64>,
    pub events_written: Option<u64>,
    pub triggers_written: Option<u64>,
    pub queue_bytes: Option<u64>,
    pub finalized: bool,
    pub error: Option<String>,
    pub error_category: Option<String>,
    pub outcome: BridgeRecordingOutcome,
    pub raw_evidence: BridgeRawEvidenceSnapshot,
    pub derived_mcap: BridgeDerivedMcapSnapshot,
}

impl Default for BridgeRecordingSnapshot {
    fn default() -> Self {
        Self {
            phase: None,
            path: None,
            bytes_written: None,
            events_written: None,
            triggers_written: None,
            queue_bytes: None,
            finalized: false,
            error: None,
            error_category: None,
            outcome: BridgeRecordingOutcome::Unknown,
            raw_evidence: BridgeRawEvidenceSnapshot::default(),
            derived_mcap: BridgeDerivedMcapSnapshot::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeDisplayMode {
    Manual,
    Automatic,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeDisplayPreset {
    Balanced,
    Detail,
    Context,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeDisplayAdjustmentReason {
    Unknown,
    Manual,
    AwaitingStatistics,
    TargetEventCount,
    MinimumWindow,
    MaximumWindow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeDisplayAdjustmentProvenance {
    Unknown,
    ApplicationPolicy,
    EventBatchSensorClock,
    ManualRequest,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BridgeDisplayAdjustmentSnapshot {
    pub applied_accumulation_ms: u32,
    pub mode: BridgeDisplayMode,
    pub preset: BridgeDisplayPreset,
    pub reason: BridgeDisplayAdjustmentReason,
    pub provenance: BridgeDisplayAdjustmentProvenance,
    pub observed_batches: Option<u32>,
    pub median_events_per_us: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgePreviewFrameSummary {
    pub sequence: u64,
    pub sensor_clock_us: u64,
    pub positive_count: u64,
    pub negative_count: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BridgePreviewSnapshot {
    pub sequence: Option<u64>,
    pub fps: Option<f64>,
    pub accumulation_ms: Option<u32>,
    pub paused: bool,
    pub skipped_batches: Option<u64>,
    pub processing_ms: Option<f64>,
    pub display_adjustment: Option<BridgeDisplayAdjustmentSnapshot>,
    pub frame: Option<BridgePreviewFrameSummary>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeVisualizationPhase {
    Disabled,
    Connecting,
    Connected,
    Failed,
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BridgeVisualizationSnapshot {
    pub phase: Option<BridgeVisualizationPhase>,
    pub sampled_events: Option<u64>,
    pub skipped_batches: Option<u64>,
    pub queue_bytes: Option<u64>,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgePiezoPhase {
    Absent,
    Connecting,
    Streaming,
    Failed,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BridgePiezoSignalStats {
    pub sequence: u64,
    pub window_start_us: u64,
    pub window_end_us: u64,
    pub bucket_count: usize,
    pub median_mv: f64,
    pub min_mv: f64,
    pub max_mv: f64,
    pub samples: usize,
    pub duration_s: f64,
    pub onset_bucket_start_us: Vec<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BridgePiezoSnapshot {
    pub phase: Option<BridgePiezoPhase>,
    pub port: Option<String>,
    pub samples_received: Option<u64>,
    pub latest: Option<BridgePiezoSignalStats>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeBenchInstrumentTargets {
    #[default]
    None,
    WavegenOnly,
    ScopeOnly,
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeWaveformFunction {
    Sine,
    Square,
    Ramp,
    Pulse,
    Noise,
    Dc,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct BridgeBenchPreset {
    pub waveform: BridgeWaveformFunction,
    pub frequency_hz: f64,
    pub amplitude_vpp: f64,
    pub offset_v: f64,
    pub phase_deg: f64,
    pub sync: bool,
    pub scope_ch4_scale_v_per_div: f64,
    pub scope_timebase_scale_s_per_div: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeInstrumentSetup {
    #[default]
    Idle,
    Staged {
        applied_unix_ms: u64,
    },
    Armed {
        applied_unix_ms: u64,
    },
    Unreachable,
    Failed {
        message: String,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeRecordingPreparationStage {
    #[default]
    Idle,
    CalibratingHotPixels,
    DarkeningDisplays,
    ArmingBench,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeRecordingPreparation {
    #[default]
    Idle,
    CalibratingHotPixels {
        destination: String,
    },
    DarkeningDisplays {
        destination: String,
    },
    ArmingBench {
        destination: String,
        targets: BridgeBenchInstrumentTargets,
        preset_summary: String,
    },
    Failed {
        stage: BridgeRecordingPreparationStage,
        message: String,
    },
    Cancelled {
        stage: BridgeRecordingPreparationStage,
        message: String,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeInstrumentDisplay {
    #[default]
    Unknown,
    Unreachable,
    Failed {
        message: String,
    },
    DarkConfirmed,
    BlankedConfirmed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BridgeBenchAttribute {
    pub attribute_id: String,
    pub label: String,
    pub unit: String,
    pub value: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BridgeBenchInstrumentSnapshot {
    pub display: BridgeInstrumentDisplay,
    pub setup: BridgeInstrumentSetup,
    pub attributes: Option<Vec<BridgeBenchAttribute>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BridgeBenchSnapshot {
    pub displays_required: bool,
    pub auto_setup_enabled: bool,
    pub configured_targets: BridgeBenchInstrumentTargets,
    pub applied_targets: BridgeBenchInstrumentTargets,
    pub wavegen_setup: BridgeInstrumentSetup,
    pub scope_setup: BridgeInstrumentSetup,
    pub setup_generation: u64,
    pub applied_preset: Option<BridgeBenchPreset>,
    pub preparation_stage: BridgeRecordingPreparationStage,
    pub recording_preparation: BridgeRecordingPreparation,
    pub wavegen: BridgeBenchInstrumentSnapshot,
    pub scope: BridgeBenchInstrumentSnapshot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeApplyStatus {
    NotRequested,
    Pending,
    Rejected,
    Submitted,
    DriverCallReturned,
    AppliedUnverified,
    VerifiedReadback,
    Failed,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeReadbackMode {
    Unknown,
    DeviceReadback,
    ApplicationShadow,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeValueOrigin {
    Unknown,
    DriverDefault,
    ApplicationRequest,
    DeviceReadback,
    ApplicationShadow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeChangeMode {
    Unknown,
    LiveUpdate,
    ReopenRequired,
    ReadOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeAttributeUnit {
    Unspecified,
    Microseconds,
    EventsPerPeriod,
    Bytes,
    Buffers,
    Transfers,
    Seconds,
    Celsius,
    Pixels,
    Events,
    Packets,
    BitWords,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BridgeCapabilitySummary {
    pub id: String,
    pub id_value: u16,
    pub field_path: String,
    pub unit: BridgeAttributeUnit,
    pub readable: bool,
    pub writable: bool,
    pub change_mode: BridgeChangeMode,
    pub readback_mode: BridgeReadbackMode,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BridgeFeatureSummary {
    pub id: String,
    pub support: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BridgeCapabilitiesSummary {
    pub model: String,
    pub driver_name: String,
    pub driver_version: String,
    pub configuration_schema_version: u16,
    pub sensor_width: u16,
    pub sensor_height: u16,
    pub readback_mode: BridgeReadbackMode,
    pub attributes: Vec<BridgeCapabilitySummary>,
    pub features: Vec<BridgeFeatureSummary>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BridgeConfigurationSnapshot {
    pub state_available: bool,
    pub capabilities_available: bool,
    pub capabilities: Option<BridgeCapabilitiesSummary>,
    pub session_generation: Option<u64>,
    pub requested_request_id: Option<u64>,
    pub acknowledged_request_id: Option<u64>,
    pub acknowledged_configuration_available: bool,
    pub apply_status: Option<BridgeApplyStatus>,
    pub readback_mode: Option<BridgeReadbackMode>,
    pub current_origin: Option<BridgeValueOrigin>,
    pub applied_origin: Option<BridgeValueOrigin>,
    pub current_available: bool,
    pub applied_available: bool,
    pub pending_configuration: bool,
    pub pending_session_generation: Option<u64>,
    pub pending_request_id: Option<u64>,
    pub pending_camera_reopen: bool,
    pub configuration_error: Option<String>,
    pub state_error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeDiagnosticKind {
    CameraUnavailable,
    CameraBusy,
    CameraPermissionDenied,
    CameraCommunicationFailure,
    CameraDecodeFailure,
    CameraConfigurationFailure,
    CameraUnsupported,
    CameraOpenFailure,
    RecordingFailure,
    RecordingDerivedOutputFailure,
    PreviewFailure,
    VisualizationFailure,
    ReplayFailure,
    WorkerFailure,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeDiagnosticSeverity {
    Recoverable,
    DataIntegrity,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BridgeSessionError {
    pub category: String,
    pub kind: BridgeDiagnosticKind,
    pub severity: BridgeDiagnosticSeverity,
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BridgeRecentDiagnostics {
    pub session_errors: Vec<BridgeSessionError>,
    pub stderr_tail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeReplaySnapshot {
    pub ready: bool,
    pub generation: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeHotPixelBaselineStatus {
    Idle,
    Running,
    Completed,
    Cancelled,
    RejectedStaleGeneration,
    RejectedAlreadyRunning,
    RejectedUnknownGeneration,
    RejectedNotIdle,
    RejectedGeometry,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BridgeHotPixelCandidate {
    pub x: u16,
    pub y: u16,
    pub event_count: u64,
    pub rate_hz: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeHotPixelProfileKind {
    Legacy,
    Unsupported,
    Active,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BridgeHotPixelReport {
    pub status: BridgeHotPixelBaselineStatus,
    pub generation: u64,
    pub sensor_width: u32,
    pub sensor_height: u32,
    pub start_sensor_clock_us: u64,
    pub end_sensor_clock_us: u64,
    pub window_duration_us: u64,
    pub sampled_event_count: u64,
    pub median_rate_hz: f64,
    pub threshold_rate_hz: f64,
    pub candidate_count: u32,
    pub overflow_count: u32,
    pub candidates: Vec<BridgeHotPixelCandidate>,
    pub profile_kind: BridgeHotPixelProfileKind,
    pub pixel_mask_word_count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeHotPixelCancellationReason {
    CameraReopen,
    SessionGenerationChanged,
    SourceNotReady,
    CalibratedRecordingStopped,
    WorkerReported,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum BridgeHotPixelLifecycle {
    Idle,
    Running {
        generation: u64,
        stop_requested: bool,
    },
    Completed,
    Cancelled {
        generation: u64,
        reason: BridgeHotPixelCancellationReason,
    },
    Rejected {
        generation: u64,
        message: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeHotPixelCalibrationUnavailableReason {
    NoBaseline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeHotPixelCalibrationInvalidationReason {
    ConfigurationApplySubmitted,
    CameraReopenSubmitted,
    CameraReopened,
    MaskChanged,
    SessionGenerationChanged,
    ConfigurationRejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeHotPixelCalibrationStatus {
    Unavailable {
        reason: BridgeHotPixelCalibrationUnavailableReason,
    },
    AwaitingVerification,
    Current,
    Invalidated {
        reason: BridgeHotPixelCalibrationInvalidationReason,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct BridgeHotPixelSnapshot {
    pub lifecycle: BridgeHotPixelLifecycle,
    pub next_generation: u64,
    pub latest_report: Option<BridgeHotPixelReport>,
    pub calibration_status: BridgeHotPixelCalibrationStatus,
}

#[derive(Serialize)]
struct BridgeHotPixelSnapshotSerialized<'a> {
    lifecycle: &'a BridgeHotPixelLifecycle,
    next_generation: u64,
    requested_generation: u64,
    awaiting_generation: Option<u64>,
    latest_report: &'a Option<BridgeHotPixelReport>,
    calibration_status: BridgeHotPixelCalibrationStatus,
}

#[derive(Deserialize)]
struct BridgeHotPixelSnapshotDeserialized {
    lifecycle: BridgeHotPixelLifecycle,
    next_generation: u64,
    #[serde(default)]
    requested_generation: u64,
    #[serde(default)]
    awaiting_generation: Option<u64>,
    latest_report: Option<BridgeHotPixelReport>,
    calibration_status: BridgeHotPixelCalibrationStatus,
}

impl BridgeHotPixelSnapshot {
    pub fn requested_generation(&self) -> u64 {
        self.next_generation.saturating_sub(1)
    }

    pub fn awaiting_generation(&self) -> Option<u64> {
        match &self.lifecycle {
            BridgeHotPixelLifecycle::Running { generation, .. } => Some(*generation),
            BridgeHotPixelLifecycle::Idle
            | BridgeHotPixelLifecycle::Completed
            | BridgeHotPixelLifecycle::Cancelled { .. }
            | BridgeHotPixelLifecycle::Rejected { .. } => None,
        }
    }
}

impl Serialize for BridgeHotPixelSnapshot {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        BridgeHotPixelSnapshotSerialized {
            lifecycle: &self.lifecycle,
            next_generation: self.next_generation,
            requested_generation: self.requested_generation(),
            awaiting_generation: self.awaiting_generation(),
            latest_report: &self.latest_report,
            calibration_status: self.calibration_status,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for BridgeHotPixelSnapshot {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let BridgeHotPixelSnapshotDeserialized {
            lifecycle,
            next_generation,
            requested_generation: _requested_generation,
            awaiting_generation: _awaiting_generation,
            latest_report,
            calibration_status,
        } = BridgeHotPixelSnapshotDeserialized::deserialize(deserializer)?;
        Ok(Self {
            lifecycle,
            next_generation,
            latest_report,
            calibration_status,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeDiscoveryState {
    Unknown,
    Searching,
    Detected,
    NotFound,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeUsbSpeed {
    Unknown,
    Low,
    Full,
    High,
    Super,
    SuperPlus,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedCamera {
    pub display_name: String,
    pub serial: Option<String>,
    pub usb_speed: BridgeUsbSpeed,
    pub supported: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedDiscovery {
    pub state: BridgeDiscoveryState,
    pub error: Option<String>,
    pub cameras: Vec<CachedCamera>,
}

#[derive(Serialize)]
struct CachedDiscoverySerialized<'a> {
    state: BridgeDiscoveryState,
    error: &'a Option<String>,
    cameras: &'a [CachedCamera],
    supported_count: usize,
    unsupported_count: usize,
}

#[derive(Deserialize)]
struct CachedDiscoveryDeserialized {
    state: BridgeDiscoveryState,
    error: Option<String>,
    cameras: Vec<CachedCamera>,
    #[serde(default)]
    supported_count: usize,
    #[serde(default)]
    unsupported_count: usize,
}

impl Serialize for CachedDiscovery {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        CachedDiscoverySerialized {
            state: self.state,
            error: &self.error,
            cameras: &self.cameras,
            supported_count: self.supported_count(),
            unsupported_count: self.unsupported_count(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for CachedDiscovery {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let CachedDiscoveryDeserialized {
            state,
            error,
            cameras,
            supported_count: _supported_count,
            unsupported_count: _unsupported_count,
        } = CachedDiscoveryDeserialized::deserialize(deserializer)?;
        Ok(Self {
            state,
            error,
            cameras,
        })
    }
}

impl CachedDiscovery {
    pub fn new(
        state: BridgeDiscoveryState,
        error: Option<String>,
        cameras: Vec<CachedCamera>,
    ) -> Self {
        Self {
            state,
            error,
            cameras,
        }
    }

    pub fn supported_count(&self) -> usize {
        self.cameras
            .iter()
            .filter(|camera| camera.supported)
            .count()
    }

    pub fn unsupported_count(&self) -> usize {
        self.cameras.len() - self.supported_count()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaintEvidence {
    pub painted_sequence: u64,
    pub painted_sensor_clock_us: u64,
    pub positive_count: u64,
    pub negative_count: u64,
    pub digest: u64,
}

impl PaintEvidence {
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

    pub fn from_preview_frame(frame: &crate::process_supervisor::PreviewFrame) -> Self {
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BridgeSnapshot {
    pub app: BridgeAppSnapshot,
    pub acquisition: BridgeAcquisitionSnapshot,
    pub recording: BridgeRecordingSnapshot,
    pub preview: BridgePreviewSnapshot,
    pub visualization: BridgeVisualizationSnapshot,
    pub piezo: BridgePiezoSnapshot,
    pub configuration: BridgeConfigurationSnapshot,
    pub recent_diagnostics: BridgeRecentDiagnostics,
    pub replay: BridgeReplaySnapshot,
    pub hot_pixel: BridgeHotPixelSnapshot,
    pub bench: BridgeBenchSnapshot,
    pub discovery: Option<CachedDiscovery>,
    pub paint: Option<PaintEvidence>,
}

impl BridgeSnapshot {
    fn from_snapshot(
        snapshot: &Snapshot,
        discovery: Option<CachedDiscovery>,
        paint: Option<PaintEvidence>,
        bench: BridgeBenchSnapshot,
    ) -> Self {
        Self {
            app: bridge_app(snapshot),
            acquisition: bridge_acquisition(snapshot),
            recording: bridge_recording(snapshot),
            preview: bridge_preview(snapshot),
            visualization: bridge_visualization(snapshot),
            piezo: bridge_piezo(snapshot),
            configuration: bridge_configuration(snapshot),
            recent_diagnostics: bridge_recent_diagnostics(snapshot),
            replay: BridgeReplaySnapshot {
                ready: snapshot.replay_analysis_ready.is_some(),
                generation: snapshot
                    .replay_analysis_ready
                    .as_ref()
                    .map(|ready| ready.generation.0),
            },
            hot_pixel: bridge_hot_pixel(snapshot),
            bench,
            discovery,
            paint,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BridgeSnapshotEnvelope {
    pub bridge_sequence: u64,
    pub harvested_wall_clock_unix_ms: u64,
    pub snapshot_age_ms: u64,
    pub stale: bool,
    pub diagnostic_sequence: Option<u64>,
    pub session_generation: Option<u64>,
    pub sensor_clock_us: Option<u64>,
    pub snapshot: BridgeSnapshot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeTool {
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

impl BridgeTool {
    pub(crate) const fn from_core(tool: BridgeReadTool) -> Self {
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

    #[cfg(test)]
    pub(crate) const fn to_core(self) -> BridgeReadTool {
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeCommand {
    PausePreview,
    ResumePreview,
    StartRerunStream,
    StopRerunStream,
    StartRecording,
    StopRecording,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BridgeCommandOutcome {
    pub command: BridgeCommand,
    pub accepted: bool,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BridgeMessage {
    Request {
        id: u64,
        tool: BridgeTool,
    },
    Command {
        id: u64,
        command: BridgeCommand,
    },
    Response {
        id: u64,
        result: Box<Result<BridgeSnapshotEnvelope, String>>,
    },
    CommandResult {
        id: u64,
        outcome: BridgeCommandOutcome,
    },
}

fn bridge_app(snapshot: &Snapshot) -> BridgeAppSnapshot {
    BridgeAppSnapshot {
        phase: match snapshot.phase {
            Phase::Idle => BridgePhase::Idle,
            Phase::Starting => BridgePhase::Starting,
            Phase::Running => BridgePhase::Running,
            Phase::Stopping => BridgePhase::Stopping,
            Phase::Completed => BridgePhase::Completed,
            Phase::Error => BridgePhase::Error,
        },
        source: snapshot.source.map(|source| match source {
            crate::capture_protocol::Source::Camera => BridgeSource::Camera,
            crate::capture_protocol::Source::Synthetic => BridgeSource::Synthetic,
            crate::capture_protocol::Source::Replay => BridgeSource::Replay,
        }),
        camera_ready: snapshot.camera_ready,
        message: snapshot.message.clone(),
        elapsed_s: snapshot.elapsed.as_secs_f64(),
        total_events: snapshot.total_events,
        output_bytes: snapshot.output_bytes,
        event_rate_hz: snapshot.event_rate,
        completion_reason: snapshot.completion_reason.map(|reason| match reason {
            CompletionReason::NaturalEnd => BridgeCompletionReason::NaturalEnd,
            CompletionReason::OperatorStop => BridgeCompletionReason::OperatorStop,
            CompletionReason::Failed => BridgeCompletionReason::Failed,
        }),
    }
}

fn bridge_acquisition(snapshot: &Snapshot) -> BridgeAcquisitionSnapshot {
    match &snapshot.diagnostics {
        Some(diagnostics) => {
            let acquisition = &diagnostics.acquisition;
            BridgeAcquisitionSnapshot {
                sensor_clock_us: acquisition.sensor_clock_us,
                total_events: acquisition.total_events,
                positive_events: acquisition.positive_events,
                negative_events: acquisition.negative_events,
                total_rate_hz: acquisition.total_rate_hz,
                positive_rate_hz: acquisition.positive_rate_hz,
                negative_rate_hz: acquisition.negative_rate_hz,
                backlog: acquisition.backlog,
                dropped_packets: acquisition.dropped_packets,
                dropped_packets_available: acquisition.dropped_packets_available,
                delivery_latency_ms: acquisition.delivery_latency_ms,
                driver_status_available: acquisition.driver_status_available,
                representative_window: acquisition.representative_window.as_ref().map(|window| {
                    BridgeRepresentativeEventWindow {
                        bucket_duration_us: window.bucket_duration_us,
                        window_duration_us: window.window_duration_us,
                        total_events: window.total_events,
                        positive_events: window.positive_events,
                        negative_events: window.negative_events,
                        total_rate_hz: window.total_rate_hz,
                        positive_rate_hz: window.positive_rate_hz,
                        negative_rate_hz: window.negative_rate_hz,
                        buckets: window
                            .buckets
                            .iter()
                            .map(|bucket| BridgeEventWindowBucket {
                                start_us: bucket.start_us,
                                total_events: bucket.total_events,
                                positive_events: bucket.positive_events,
                                negative_events: bucket.negative_events,
                            })
                            .collect(),
                    }
                }),
            }
        }
        None => BridgeAcquisitionSnapshot::default(),
    }
}

fn bridge_recording_phase(phase: wire::RecordingPhase) -> BridgeRecordingPhase {
    match phase {
        wire::RecordingPhase::Idle => BridgeRecordingPhase::Idle,
        wire::RecordingPhase::Starting => BridgeRecordingPhase::Starting,
        wire::RecordingPhase::Recording => BridgeRecordingPhase::Recording,
        wire::RecordingPhase::Flushing => BridgeRecordingPhase::Flushing,
        wire::RecordingPhase::Completed => BridgeRecordingPhase::Completed,
        wire::RecordingPhase::Failed => BridgeRecordingPhase::Failed,
    }
}

fn bridge_recording_outcome(outcome: wire::RecordingOutcome) -> BridgeRecordingOutcome {
    match outcome {
        wire::RecordingOutcome::Unknown => BridgeRecordingOutcome::Unknown,
        wire::RecordingOutcome::Completed => BridgeRecordingOutcome::Completed,
        wire::RecordingOutcome::FailedIncomplete => BridgeRecordingOutcome::FailedIncomplete,
        wire::RecordingOutcome::AbortedIncomplete => BridgeRecordingOutcome::AbortedIncomplete,
        wire::RecordingOutcome::Rejected => BridgeRecordingOutcome::Rejected,
    }
}

fn bridge_raw_evidence_phase(phase: wire::RawEvidencePhase) -> BridgeRawEvidencePhase {
    match phase {
        wire::RawEvidencePhase::Idle => BridgeRawEvidencePhase::Idle,
        wire::RawEvidencePhase::Recording => BridgeRawEvidencePhase::Recording,
        wire::RawEvidencePhase::Finalizing => BridgeRawEvidencePhase::Finalizing,
        wire::RawEvidencePhase::Complete => BridgeRawEvidencePhase::Complete,
        wire::RawEvidencePhase::Failed => BridgeRawEvidencePhase::Failed,
    }
}

fn bridge_derived_mcap_phase(phase: wire::DerivedMcapPhase) -> BridgeDerivedMcapPhase {
    match phase {
        wire::DerivedMcapPhase::Idle => BridgeDerivedMcapPhase::Idle,
        wire::DerivedMcapPhase::Live => BridgeDerivedMcapPhase::Live,
        wire::DerivedMcapPhase::LiveUnavailable => BridgeDerivedMcapPhase::LiveUnavailable,
        wire::DerivedMcapPhase::DerivingFromRaw => BridgeDerivedMcapPhase::DerivingFromRaw,
        wire::DerivedMcapPhase::Complete => BridgeDerivedMcapPhase::Complete,
        wire::DerivedMcapPhase::Unavailable => BridgeDerivedMcapPhase::Unavailable,
    }
}

fn bridge_recording(snapshot: &Snapshot) -> BridgeRecordingSnapshot {
    match &snapshot.diagnostics {
        Some(diagnostics) => {
            let recording = &diagnostics.recording;
            BridgeRecordingSnapshot {
                phase: recording.phase.map(bridge_recording_phase),
                path: recording.path.clone(),
                bytes_written: recording.bytes_written,
                events_written: recording.events_written,
                triggers_written: recording.triggers_written,
                queue_bytes: recording.queue_bytes,
                finalized: recording.finalized,
                error: recording.error.clone(),
                error_category: recording.error_category.clone(),
                outcome: bridge_recording_outcome(recording.outcome),
                raw_evidence: BridgeRawEvidenceSnapshot {
                    phase: recording.raw_evidence.phase.map(bridge_raw_evidence_phase),
                    path: recording.raw_evidence.path.clone(),
                    bytes_written: recording.raw_evidence.bytes_written,
                    blocks_written: recording.raw_evidence.blocks_written,
                    blocks_admitted: recording.raw_evidence.blocks_admitted,
                    finalized: recording.raw_evidence.finalized,
                    error: recording.raw_evidence.error.clone(),
                    error_category: recording.raw_evidence.error_category.clone(),
                },
                derived_mcap: BridgeDerivedMcapSnapshot {
                    phase: recording.derived_mcap.phase.map(bridge_derived_mcap_phase),
                    path: recording.derived_mcap.path.clone(),
                    events_written: recording.derived_mcap.events_written,
                    triggers_written: recording.derived_mcap.triggers_written,
                    bytes_written: recording.derived_mcap.bytes_written,
                    queue_bytes: recording.derived_mcap.queue_bytes,
                    queue_high_water_bytes: recording.derived_mcap.queue_high_water_bytes,
                    live_failures: recording.derived_mcap.live_failures,
                    admission_failures: recording.derived_mcap.admission_failures,
                    recovery_attempts: recording.derived_mcap.recovery_attempts,
                    derivation_elapsed_ms: recording.derived_mcap.derivation_elapsed_ms,
                    finalized: recording.derived_mcap.finalized,
                    error: recording.derived_mcap.error.clone(),
                    error_category: recording.derived_mcap.error_category.clone(),
                    piezo_samples_written: recording.derived_mcap.piezo_samples_written,
                },
            }
        }
        None => BridgeRecordingSnapshot::default(),
    }
}

fn bridge_preview(snapshot: &Snapshot) -> BridgePreviewSnapshot {
    let frame = snapshot
        .frame
        .as_ref()
        .map(|frame| BridgePreviewFrameSummary {
            sequence: frame.sequence,
            sensor_clock_us: frame.sensor_clock_us,
            positive_count: frame.positive_count,
            negative_count: frame.negative_count,
        });
    match &snapshot.diagnostics {
        Some(diagnostics) => {
            let preview = &diagnostics.preview;
            BridgePreviewSnapshot {
                sequence: preview.sequence,
                fps: preview.fps,
                accumulation_ms: preview.accumulation_ms,
                paused: preview.paused,
                skipped_batches: preview.skipped_batches,
                processing_ms: preview.processing_ms,
                display_adjustment: preview.display_adjustment.as_ref().map(|adjustment| {
                    BridgeDisplayAdjustmentSnapshot {
                        applied_accumulation_ms: adjustment.applied_accumulation_ms,
                        mode: match adjustment.mode {
                            wire::DisplayMode::Manual => BridgeDisplayMode::Manual,
                            wire::DisplayMode::Automatic => BridgeDisplayMode::Automatic,
                        },
                        preset: match adjustment.preset {
                            wire::DisplayPreset::Balanced => BridgeDisplayPreset::Balanced,
                            wire::DisplayPreset::Detail => BridgeDisplayPreset::Detail,
                            wire::DisplayPreset::Context => BridgeDisplayPreset::Context,
                        },
                        reason: match adjustment.reason {
                            wire::DisplayAdjustmentReason::Unknown => {
                                BridgeDisplayAdjustmentReason::Unknown
                            }
                            wire::DisplayAdjustmentReason::Manual => {
                                BridgeDisplayAdjustmentReason::Manual
                            }
                            wire::DisplayAdjustmentReason::AwaitingStatistics => {
                                BridgeDisplayAdjustmentReason::AwaitingStatistics
                            }
                            wire::DisplayAdjustmentReason::TargetEventCount => {
                                BridgeDisplayAdjustmentReason::TargetEventCount
                            }
                            wire::DisplayAdjustmentReason::MinimumWindow => {
                                BridgeDisplayAdjustmentReason::MinimumWindow
                            }
                            wire::DisplayAdjustmentReason::MaximumWindow => {
                                BridgeDisplayAdjustmentReason::MaximumWindow
                            }
                        },
                        provenance: match adjustment.provenance {
                            wire::DisplayAdjustmentProvenance::Unknown => {
                                BridgeDisplayAdjustmentProvenance::Unknown
                            }
                            wire::DisplayAdjustmentProvenance::ApplicationPolicy => {
                                BridgeDisplayAdjustmentProvenance::ApplicationPolicy
                            }
                            wire::DisplayAdjustmentProvenance::EventBatchSensorClock => {
                                BridgeDisplayAdjustmentProvenance::EventBatchSensorClock
                            }
                            wire::DisplayAdjustmentProvenance::ManualRequest => {
                                BridgeDisplayAdjustmentProvenance::ManualRequest
                            }
                        },
                        observed_batches: adjustment.observed_batches,
                        median_events_per_us: adjustment.median_events_per_us,
                    }
                }),
                frame,
            }
        }
        None => BridgePreviewSnapshot {
            frame,
            ..BridgePreviewSnapshot::default()
        },
    }
}

fn bridge_visualization_phase(phase: wire::VisualizationPhase) -> BridgeVisualizationPhase {
    match phase {
        wire::VisualizationPhase::Disabled => BridgeVisualizationPhase::Disabled,
        wire::VisualizationPhase::Connecting => BridgeVisualizationPhase::Connecting,
        wire::VisualizationPhase::Connected => BridgeVisualizationPhase::Connected,
        wire::VisualizationPhase::Failed => BridgeVisualizationPhase::Failed,
    }
}

fn bridge_visualization(snapshot: &Snapshot) -> BridgeVisualizationSnapshot {
    match &snapshot.diagnostics {
        Some(diagnostics) => {
            let visualization = &diagnostics.visualization;
            BridgeVisualizationSnapshot {
                phase: visualization.phase.map(bridge_visualization_phase),
                sampled_events: visualization.sampled_events,
                skipped_batches: visualization.skipped_batches,
                queue_bytes: visualization.queue_bytes,
                error: visualization.error.clone(),
            }
        }
        None => BridgeVisualizationSnapshot::default(),
    }
}

fn bridge_piezo_phase(phase: wire::PiezoPhase) -> BridgePiezoPhase {
    match phase {
        wire::PiezoPhase::Absent => BridgePiezoPhase::Absent,
        wire::PiezoPhase::Connecting => BridgePiezoPhase::Connecting,
        wire::PiezoPhase::Streaming => BridgePiezoPhase::Streaming,
        wire::PiezoPhase::Failed => BridgePiezoPhase::Failed,
    }
}

fn bridge_piezo(snapshot: &Snapshot) -> BridgePiezoSnapshot {
    let (phase, port, samples_received) = match &snapshot.diagnostics {
        Some(diagnostics) => (
            diagnostics.piezo.phase.map(bridge_piezo_phase),
            diagnostics.piezo.port.clone(),
            diagnostics.piezo.samples_received,
        ),
        None => (None, None, None),
    };
    let latest = snapshot
        .piezo_frame
        .as_ref()
        .map(|frame| BridgePiezoSignalStats {
            sequence: frame.sequence,
            window_start_us: frame.window_start_us,
            window_end_us: frame.window_end_us,
            bucket_count: frame.buckets.len(),
            median_mv: f64::from(frame.stats.median_mv),
            min_mv: f64::from(frame.stats.min_mv),
            max_mv: f64::from(frame.stats.max_mv),
            samples: frame.stats.samples,
            duration_s: frame.stats.duration_s,
            onset_bucket_start_us: frame
                .onsets
                .iter()
                .filter_map(|index| frame.buckets.get(*index).map(|bucket| bucket.start_us))
                .collect(),
        });
    BridgePiezoSnapshot {
        phase,
        port,
        samples_received,
        latest,
    }
}

fn bridge_bench_targets(
    targets: native_instruments::BenchInstrumentTargets,
) -> BridgeBenchInstrumentTargets {
    match targets {
        native_instruments::BenchInstrumentTargets::None => BridgeBenchInstrumentTargets::None,
        native_instruments::BenchInstrumentTargets::WavegenOnly => {
            BridgeBenchInstrumentTargets::WavegenOnly
        }
        native_instruments::BenchInstrumentTargets::ScopeOnly => {
            BridgeBenchInstrumentTargets::ScopeOnly
        }
        native_instruments::BenchInstrumentTargets::Both => BridgeBenchInstrumentTargets::Both,
    }
}

fn bridge_waveform_function(
    waveform: native_instruments::WaveformFunction,
) -> BridgeWaveformFunction {
    match waveform {
        native_instruments::WaveformFunction::Sine => BridgeWaveformFunction::Sine,
        native_instruments::WaveformFunction::Square => BridgeWaveformFunction::Square,
        native_instruments::WaveformFunction::Ramp => BridgeWaveformFunction::Ramp,
        native_instruments::WaveformFunction::Pulse => BridgeWaveformFunction::Pulse,
        native_instruments::WaveformFunction::Noise => BridgeWaveformFunction::Noise,
        native_instruments::WaveformFunction::Dc => BridgeWaveformFunction::Dc,
    }
}

fn bridge_bench_preset(preset: &native_instruments::BenchPreset) -> BridgeBenchPreset {
    BridgeBenchPreset {
        waveform: bridge_waveform_function(preset.wavegen.waveform),
        frequency_hz: preset.wavegen.frequency_hz,
        amplitude_vpp: preset.wavegen.amplitude_vpp,
        offset_v: preset.wavegen.offset_v,
        phase_deg: preset.wavegen.phase_deg,
        sync: preset.wavegen.sync,
        scope_ch4_scale_v_per_div: preset.scope.ch4_scale_v_per_div,
        scope_timebase_scale_s_per_div: preset.scope.timebase_scale_s_per_div,
    }
}

fn bridge_instrument_setup(
    state: &native_instruments::InstrumentSetupState,
) -> BridgeInstrumentSetup {
    match state {
        native_instruments::InstrumentSetupState::Idle => BridgeInstrumentSetup::Idle,
        native_instruments::InstrumentSetupState::Staged { applied_unix_ms } => {
            BridgeInstrumentSetup::Staged {
                applied_unix_ms: *applied_unix_ms,
            }
        }
        native_instruments::InstrumentSetupState::Armed { applied_unix_ms } => {
            BridgeInstrumentSetup::Armed {
                applied_unix_ms: *applied_unix_ms,
            }
        }
        native_instruments::InstrumentSetupState::Unreachable => BridgeInstrumentSetup::Unreachable,
        native_instruments::InstrumentSetupState::Failed { message, .. } => {
            BridgeInstrumentSetup::Failed {
                message: message.clone(),
            }
        }
    }
}

fn bridge_recording_preparation_stage(
    stage: RecordingPreparationStage,
) -> BridgeRecordingPreparationStage {
    match stage {
        RecordingPreparationStage::Idle => BridgeRecordingPreparationStage::Idle,
        RecordingPreparationStage::CalibratingHotPixels => {
            BridgeRecordingPreparationStage::CalibratingHotPixels
        }
        RecordingPreparationStage::DarkeningDisplays => {
            BridgeRecordingPreparationStage::DarkeningDisplays
        }
        RecordingPreparationStage::ArmingBench => BridgeRecordingPreparationStage::ArmingBench,
        RecordingPreparationStage::Failed => BridgeRecordingPreparationStage::Failed,
        RecordingPreparationStage::Cancelled => BridgeRecordingPreparationStage::Cancelled,
    }
}

fn bridge_recording_preparation(
    preparation: &RecordingPreparationSnapshot,
) -> BridgeRecordingPreparation {
    match preparation {
        RecordingPreparationSnapshot::Idle => BridgeRecordingPreparation::Idle,
        RecordingPreparationSnapshot::CalibratingHotPixels { destination } => {
            BridgeRecordingPreparation::CalibratingHotPixels {
                destination: destination.clone(),
            }
        }
        RecordingPreparationSnapshot::DarkeningDisplays { destination } => {
            BridgeRecordingPreparation::DarkeningDisplays {
                destination: destination.clone(),
            }
        }
        RecordingPreparationSnapshot::ArmingBench {
            destination,
            targets,
            preset_summary,
        } => BridgeRecordingPreparation::ArmingBench {
            destination: destination.clone(),
            targets: bridge_bench_targets(*targets),
            preset_summary: preset_summary.clone(),
        },
        RecordingPreparationSnapshot::Failed { stage, message } => {
            BridgeRecordingPreparation::Failed {
                stage: bridge_recording_preparation_stage(*stage),
                message: message.clone(),
            }
        }
        RecordingPreparationSnapshot::Cancelled { stage, message } => {
            BridgeRecordingPreparation::Cancelled {
                stage: bridge_recording_preparation_stage(*stage),
                message: message.clone(),
            }
        }
    }
}

fn bridge_instrument_display(
    state: &native_instruments::InstrumentDisplayState,
) -> BridgeInstrumentDisplay {
    match state {
        native_instruments::InstrumentDisplayState::Unknown => BridgeInstrumentDisplay::Unknown,
        native_instruments::InstrumentDisplayState::Unreachable => {
            BridgeInstrumentDisplay::Unreachable
        }
        native_instruments::InstrumentDisplayState::Failed { message } => {
            BridgeInstrumentDisplay::Failed {
                message: message.clone(),
            }
        }
        native_instruments::InstrumentDisplayState::DarkConfirmed => {
            BridgeInstrumentDisplay::DarkConfirmed
        }
        native_instruments::InstrumentDisplayState::BlankedConfirmed => {
            BridgeInstrumentDisplay::BlankedConfirmed
        }
    }
}

fn bridge_bench_instrument(
    kind: native_instruments::InstrumentKind,
    display: &native_instruments::InstrumentDisplayState,
    setup: &native_instruments::InstrumentSetupState,
    snapshot: &Option<native_instruments::InstrumentSnapshot>,
) -> BridgeBenchInstrumentSnapshot {
    let attributes = snapshot.as_ref().map(|snapshot| {
        native_instruments::registry_for(kind)
            .iter()
            .filter_map(|definition| {
                snapshot
                    .get(&definition.id)
                    .map(|value| BridgeBenchAttribute {
                        attribute_id: definition.id.token().to_owned(),
                        label: definition.label.to_owned(),
                        unit: definition.unit.to_owned(),
                        value: native_instruments::format_attribute_value(value),
                    })
            })
            .collect::<Vec<_>>()
    });
    BridgeBenchInstrumentSnapshot {
        display: bridge_instrument_display(display),
        setup: bridge_instrument_setup(setup),
        attributes,
    }
}

fn bridge_bench(supervisor: &Supervisor) -> BridgeBenchSnapshot {
    let update = supervisor.bench_state_snapshot();
    let preparation = supervisor.recording_preparation();
    let wavegen_setup = bridge_instrument_setup(&update.wavegen_setup);
    let scope_setup = bridge_instrument_setup(&update.scope_setup);
    BridgeBenchSnapshot {
        displays_required: supervisor.bench_displays_required(),
        auto_setup_enabled: supervisor.bench_auto_setup_enabled(),
        configured_targets: bridge_bench_targets(supervisor.bench_setup_targets()),
        applied_targets: bridge_bench_targets(update.applied_targets),
        wavegen_setup,
        scope_setup,
        setup_generation: update.setup_generation,
        applied_preset: update.applied_preset.as_ref().map(bridge_bench_preset),
        preparation_stage: bridge_recording_preparation_stage(preparation.stage()),
        recording_preparation: bridge_recording_preparation(&preparation),
        wavegen: bridge_bench_instrument(
            native_instruments::InstrumentKind::WaveformGenerator,
            &update.wavegen_display,
            &update.wavegen_setup,
            &update.wavegen_snapshot,
        ),
        scope: bridge_bench_instrument(
            native_instruments::InstrumentKind::Oscilloscope,
            &update.scope_display,
            &update.scope_setup,
            &update.scope_snapshot,
        ),
    }
}

fn bridge_apply_status(status: wire::ApplyStatus) -> BridgeApplyStatus {
    match status {
        wire::ApplyStatus::NotRequested => BridgeApplyStatus::NotRequested,
        wire::ApplyStatus::Pending => BridgeApplyStatus::Pending,
        wire::ApplyStatus::Rejected => BridgeApplyStatus::Rejected,
        wire::ApplyStatus::Submitted => BridgeApplyStatus::Submitted,
        wire::ApplyStatus::DriverCallReturned => BridgeApplyStatus::DriverCallReturned,
        wire::ApplyStatus::AppliedUnverified => BridgeApplyStatus::AppliedUnverified,
        wire::ApplyStatus::VerifiedReadback => BridgeApplyStatus::VerifiedReadback,
        wire::ApplyStatus::Failed => BridgeApplyStatus::Failed,
    }
}

fn bridge_readback_mode(mode: wire::ReadbackMode) -> BridgeReadbackMode {
    match mode {
        wire::ReadbackMode::Unknown => BridgeReadbackMode::Unknown,
        wire::ReadbackMode::DeviceReadback => BridgeReadbackMode::DeviceReadback,
        wire::ReadbackMode::ApplicationShadow => BridgeReadbackMode::ApplicationShadow,
        wire::ReadbackMode::Unavailable => BridgeReadbackMode::Unavailable,
    }
}

fn bridge_value_origin(origin: wire::ValueOrigin) -> BridgeValueOrigin {
    match origin {
        wire::ValueOrigin::Unknown => BridgeValueOrigin::Unknown,
        wire::ValueOrigin::DriverDefault => BridgeValueOrigin::DriverDefault,
        wire::ValueOrigin::ApplicationRequest => BridgeValueOrigin::ApplicationRequest,
        wire::ValueOrigin::DeviceReadback => BridgeValueOrigin::DeviceReadback,
        wire::ValueOrigin::ApplicationShadow => BridgeValueOrigin::ApplicationShadow,
    }
}

fn bridge_change_mode(mode: wire::ChangeMode) -> BridgeChangeMode {
    match mode {
        wire::ChangeMode::Unknown => BridgeChangeMode::Unknown,
        wire::ChangeMode::LiveUpdate => BridgeChangeMode::LiveUpdate,
        wire::ChangeMode::ReopenRequired => BridgeChangeMode::ReopenRequired,
        wire::ChangeMode::ReadOnly => BridgeChangeMode::ReadOnly,
    }
}

fn bridge_attribute_unit(unit: wire::AttributeUnit) -> BridgeAttributeUnit {
    match unit {
        wire::AttributeUnit::Unspecified => BridgeAttributeUnit::Unspecified,
        wire::AttributeUnit::Microseconds => BridgeAttributeUnit::Microseconds,
        wire::AttributeUnit::EventsPerPeriod => BridgeAttributeUnit::EventsPerPeriod,
        wire::AttributeUnit::Bytes => BridgeAttributeUnit::Bytes,
        wire::AttributeUnit::Buffers => BridgeAttributeUnit::Buffers,
        wire::AttributeUnit::Transfers => BridgeAttributeUnit::Transfers,
        wire::AttributeUnit::Seconds => BridgeAttributeUnit::Seconds,
        wire::AttributeUnit::Celsius => BridgeAttributeUnit::Celsius,
        wire::AttributeUnit::Pixels => BridgeAttributeUnit::Pixels,
        wire::AttributeUnit::Events => BridgeAttributeUnit::Events,
        wire::AttributeUnit::Packets => BridgeAttributeUnit::Packets,
        wire::AttributeUnit::BitWords => BridgeAttributeUnit::BitWords,
    }
}

fn bridge_capabilities(capabilities: &Evk4DeviceCapabilities) -> BridgeCapabilitiesSummary {
    BridgeCapabilitiesSummary {
        model: capabilities.model.name().to_owned(),
        driver_name: capabilities.driver_name.clone(),
        driver_version: capabilities.driver_version.clone(),
        configuration_schema_version: capabilities.configuration_schema_version,
        sensor_width: capabilities.width,
        sensor_height: capabilities.height,
        readback_mode: bridge_readback_mode(capabilities.readback_mode),
        attributes: capabilities
            .attributes
            .iter()
            .map(|attribute| BridgeCapabilitySummary {
                id: attribute.id.name().to_owned(),
                id_value: attribute.id.raw_value(),
                field_path: attribute.field_path.clone(),
                unit: bridge_attribute_unit(attribute.unit),
                readable: attribute.readable,
                writable: attribute.writable,
                change_mode: bridge_change_mode(attribute.change_mode),
                readback_mode: bridge_readback_mode(attribute.readback_mode),
            })
            .collect(),
        features: capabilities
            .features
            .iter()
            .map(|feature| BridgeFeatureSummary {
                id: feature.0.name().to_owned(),
                support: feature.1.name().to_owned(),
            })
            .collect(),
    }
}

fn bridge_configuration(snapshot: &Snapshot) -> BridgeConfigurationSnapshot {
    let capabilities = snapshot
        .device_capabilities
        .as_ref()
        .map(bridge_capabilities);
    let (pending_session_generation, pending_request_id) =
        match snapshot.pending_configuration_request {
            Some((session_generation, request_id)) => (Some(session_generation), Some(request_id)),
            None => (None, None),
        };
    let mut configuration = BridgeConfigurationSnapshot {
        capabilities_available: capabilities.is_some(),
        capabilities,
        acknowledged_configuration_available: snapshot.acknowledged_configuration.is_some(),
        pending_configuration: snapshot.pending_configuration_request.is_some(),
        pending_session_generation,
        pending_request_id,
        pending_camera_reopen: snapshot.pending_camera_reopen,
        configuration_error: snapshot.configuration_error.clone(),
        ..BridgeConfigurationSnapshot::default()
    };
    if let Some(state) = &snapshot.configuration_state {
        configuration.state_available = true;
        configuration.session_generation = Some(state.session_generation);
        configuration.requested_request_id = Some(state.request_id);
        configuration.acknowledged_request_id = Some(state.acknowledged_request_id);
        configuration.apply_status = Some(bridge_apply_status(state.apply_status));
        configuration.readback_mode = Some(bridge_readback_mode(state.readback_mode));
        configuration.current_origin = Some(bridge_value_origin(state.current_origin));
        configuration.applied_origin = Some(bridge_value_origin(state.applied_origin));
        configuration.current_available = state.current.is_some();
        configuration.applied_available = state.applied.is_some();
        configuration.state_error = state.error.clone();
    }
    configuration
}

fn bridge_diagnostic_kind(kind: DiagnosticKind) -> BridgeDiagnosticKind {
    match kind {
        DiagnosticKind::CameraUnavailable => BridgeDiagnosticKind::CameraUnavailable,
        DiagnosticKind::CameraBusy => BridgeDiagnosticKind::CameraBusy,
        DiagnosticKind::CameraPermissionDenied => BridgeDiagnosticKind::CameraPermissionDenied,
        DiagnosticKind::CameraCommunicationFailure => {
            BridgeDiagnosticKind::CameraCommunicationFailure
        }
        DiagnosticKind::CameraDecodeFailure => BridgeDiagnosticKind::CameraDecodeFailure,
        DiagnosticKind::CameraConfigurationFailure => {
            BridgeDiagnosticKind::CameraConfigurationFailure
        }
        DiagnosticKind::CameraUnsupported => BridgeDiagnosticKind::CameraUnsupported,
        DiagnosticKind::CameraOpenFailure => BridgeDiagnosticKind::CameraOpenFailure,
        DiagnosticKind::RecordingFailure => BridgeDiagnosticKind::RecordingFailure,
        DiagnosticKind::RecordingDerivedOutputFailure => {
            BridgeDiagnosticKind::RecordingDerivedOutputFailure
        }
        DiagnosticKind::PreviewFailure => BridgeDiagnosticKind::PreviewFailure,
        DiagnosticKind::VisualizationFailure => BridgeDiagnosticKind::VisualizationFailure,
        DiagnosticKind::ReplayFailure => BridgeDiagnosticKind::ReplayFailure,
        DiagnosticKind::WorkerFailure => BridgeDiagnosticKind::WorkerFailure,
    }
}

fn bridge_recent_diagnostics(snapshot: &Snapshot) -> BridgeRecentDiagnostics {
    BridgeRecentDiagnostics {
        session_errors: snapshot
            .session_errors
            .iter()
            .map(|diagnostic| BridgeSessionError {
                category: diagnostic.category.as_str().to_owned(),
                kind: bridge_diagnostic_kind(diagnostic.kind),
                severity: match diagnostic.severity() {
                    DiagnosticSeverity::Recoverable => BridgeDiagnosticSeverity::Recoverable,
                    DiagnosticSeverity::DataIntegrity => BridgeDiagnosticSeverity::DataIntegrity,
                },
                detail: diagnostic.detail.clone(),
            })
            .collect(),
        stderr_tail: snapshot.stderr.clone(),
    }
}

fn bridge_hot_pixel_status(status: wire::HotPixelBaselineStatus) -> BridgeHotPixelBaselineStatus {
    match status {
        wire::HotPixelBaselineStatus::Idle => BridgeHotPixelBaselineStatus::Idle,
        wire::HotPixelBaselineStatus::Running => BridgeHotPixelBaselineStatus::Running,
        wire::HotPixelBaselineStatus::Completed => BridgeHotPixelBaselineStatus::Completed,
        wire::HotPixelBaselineStatus::Cancelled => BridgeHotPixelBaselineStatus::Cancelled,
        wire::HotPixelBaselineStatus::RejectedStaleGeneration => {
            BridgeHotPixelBaselineStatus::RejectedStaleGeneration
        }
        wire::HotPixelBaselineStatus::RejectedAlreadyRunning => {
            BridgeHotPixelBaselineStatus::RejectedAlreadyRunning
        }
        wire::HotPixelBaselineStatus::RejectedUnknownGeneration => {
            BridgeHotPixelBaselineStatus::RejectedUnknownGeneration
        }
        wire::HotPixelBaselineStatus::RejectedNotIdle => {
            BridgeHotPixelBaselineStatus::RejectedNotIdle
        }
        wire::HotPixelBaselineStatus::RejectedGeometry => {
            BridgeHotPixelBaselineStatus::RejectedGeometry
        }
    }
}

fn bridge_hot_pixel_report(report: &HotPixelBaselineReport) -> BridgeHotPixelReport {
    BridgeHotPixelReport {
        status: bridge_hot_pixel_status(report.status),
        generation: report.generation,
        sensor_width: report.sensor_width,
        sensor_height: report.sensor_height,
        start_sensor_clock_us: report.start_sensor_time_us,
        end_sensor_clock_us: report.end_sensor_time_us,
        window_duration_us: report.window_duration_us,
        sampled_event_count: report.sampled_event_count,
        median_rate_hz: report.median_rate_hz,
        threshold_rate_hz: report.threshold_rate_hz,
        candidate_count: report.candidate_count,
        overflow_count: report.overflow_count,
        candidates: report
            .candidates
            .iter()
            .map(|candidate| BridgeHotPixelCandidate {
                x: candidate.x,
                y: candidate.y,
                event_count: candidate.event_count,
                rate_hz: candidate.rate_hz,
            })
            .collect(),
        profile_kind: match report.profile {
            HotPixelProfileState::Legacy => BridgeHotPixelProfileKind::Legacy,
            HotPixelProfileState::Unsupported { .. } => BridgeHotPixelProfileKind::Unsupported,
            HotPixelProfileState::Active(_) => BridgeHotPixelProfileKind::Active,
        },
        pixel_mask_word_count: report.pixel_mask.len(),
    }
}

fn bridge_hot_pixel_cancellation_reason(
    reason: HotPixelBaselineCancellationReason,
) -> BridgeHotPixelCancellationReason {
    match reason {
        HotPixelBaselineCancellationReason::CameraReopen => {
            BridgeHotPixelCancellationReason::CameraReopen
        }
        HotPixelBaselineCancellationReason::SessionGenerationChanged => {
            BridgeHotPixelCancellationReason::SessionGenerationChanged
        }
        HotPixelBaselineCancellationReason::SourceNotReady => {
            BridgeHotPixelCancellationReason::SourceNotReady
        }
        HotPixelBaselineCancellationReason::CalibratedRecordingStopped => {
            BridgeHotPixelCancellationReason::CalibratedRecordingStopped
        }
        HotPixelBaselineCancellationReason::WorkerReported => {
            BridgeHotPixelCancellationReason::WorkerReported
        }
    }
}

fn bridge_hot_pixel_calibration_status(
    status: HotPixelCalibrationStatus,
) -> BridgeHotPixelCalibrationStatus {
    match status {
        HotPixelCalibrationStatus::Unavailable(reason) => {
            BridgeHotPixelCalibrationStatus::Unavailable {
                reason: match reason {
                    HotPixelCalibrationUnavailableReason::NoBaseline => {
                        BridgeHotPixelCalibrationUnavailableReason::NoBaseline
                    }
                },
            }
        }
        HotPixelCalibrationStatus::AwaitingVerification => {
            BridgeHotPixelCalibrationStatus::AwaitingVerification
        }
        HotPixelCalibrationStatus::Current => BridgeHotPixelCalibrationStatus::Current,
        HotPixelCalibrationStatus::Invalidated(reason) => {
            BridgeHotPixelCalibrationStatus::Invalidated {
                reason: match reason {
                    HotPixelCalibrationInvalidationReason::ConfigurationApplySubmitted => {
                        BridgeHotPixelCalibrationInvalidationReason::ConfigurationApplySubmitted
                    }
                    HotPixelCalibrationInvalidationReason::CameraReopenSubmitted => {
                        BridgeHotPixelCalibrationInvalidationReason::CameraReopenSubmitted
                    }
                    HotPixelCalibrationInvalidationReason::CameraReopened => {
                        BridgeHotPixelCalibrationInvalidationReason::CameraReopened
                    }
                    HotPixelCalibrationInvalidationReason::MaskChanged => {
                        BridgeHotPixelCalibrationInvalidationReason::MaskChanged
                    }
                    HotPixelCalibrationInvalidationReason::SessionGenerationChanged => {
                        BridgeHotPixelCalibrationInvalidationReason::SessionGenerationChanged
                    }
                    HotPixelCalibrationInvalidationReason::ConfigurationRejected => {
                        BridgeHotPixelCalibrationInvalidationReason::ConfigurationRejected
                    }
                },
            }
        }
    }
}

fn bridge_hot_pixel(snapshot: &Snapshot) -> BridgeHotPixelSnapshot {
    let lifecycle = match &snapshot.hot_pixel.lifecycle {
        HotPixelBaselineLifecycle::Idle => BridgeHotPixelLifecycle::Idle,
        HotPixelBaselineLifecycle::Running {
            generation,
            stop_requested,
        } => BridgeHotPixelLifecycle::Running {
            generation: *generation,
            stop_requested: *stop_requested,
        },
        HotPixelBaselineLifecycle::Completed { .. } => BridgeHotPixelLifecycle::Completed,
        HotPixelBaselineLifecycle::Cancelled { generation, reason } => {
            BridgeHotPixelLifecycle::Cancelled {
                generation: *generation,
                reason: bridge_hot_pixel_cancellation_reason(*reason),
            }
        }
        HotPixelBaselineLifecycle::Rejected {
            generation,
            message,
        } => BridgeHotPixelLifecycle::Rejected {
            generation: *generation,
            message: message.clone(),
        },
    };
    BridgeHotPixelSnapshot {
        lifecycle,
        next_generation: snapshot.hot_pixel.next_generation,
        latest_report: snapshot
            .hot_pixel
            .latest_report
            .as_ref()
            .map(bridge_hot_pixel_report),
        calibration_status: bridge_hot_pixel_calibration_status(
            snapshot.hot_pixel_calibration.status(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::service::read_frame;
    use super::*;
    use crate::capture_protocol::{
        AcquisitionDiagnostics, DerivedMcapDiagnostics, Diagnostics, PreviewDiagnostics,
        RawEvidenceDiagnostics, RecordingDiagnostics, VisualizationDiagnostics,
    };
    use crate::piezo_graph::{PiezoBucket, PiezoSignalFrame, PiezoSignalStats};
    use crate::process_supervisor::Supervisor;
    use std::os::unix::fs::PermissionsExt;
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::Arc,
        task::{Context, Poll, Waker},
        thread,
        time::{Duration, Instant},
    };

    struct LatchWaker {
        ready: std::sync::Mutex<bool>,
        changed: std::sync::Condvar,
    }

    impl LatchWaker {
        fn new() -> Self {
            Self {
                ready: std::sync::Mutex::new(false),
                changed: std::sync::Condvar::new(),
            }
        }

        fn wake(&self) {
            let mut ready = self
                .ready
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *ready = true;
            self.changed.notify_all();
        }

        fn wait(&self, timeout: Duration) -> bool {
            let ready = self
                .ready
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let (ready, result) = self
                .changed
                .wait_timeout_while(ready, timeout, |ready| !*ready)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *ready || !result.timed_out()
        }
    }

    impl std::task::Wake for LatchWaker {
        fn wake(self: Arc<Self>) {
            self.as_ref().wake();
        }

        fn wake_by_ref(self: &Arc<Self>) {
            self.as_ref().wake();
        }
    }

    fn take_next_when_available(
        queue: &BridgeCommandQueue,
    ) -> Option<super::command_queue::BridgeQueuedCommand> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if queue.is_closed() {
                return None;
            }
            let generation = queue.generation();
            if let Some(queued) = queue.take_next() {
                return Some(queued);
            }
            let latch = Arc::new(LatchWaker::new());
            let waker = Waker::from(Arc::clone(&latch));
            let mut context = Context::from_waker(&waker);
            let mut wait = std::pin::pin!(queue.wait_since(generation));
            match wait.as_mut().poll(&mut context) {
                Poll::Ready(()) => {}
                Poll::Pending => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    assert!(
                        !remaining.is_zero(),
                        "timed out waiting for a bridge command"
                    );
                    assert!(
                        latch.wait(remaining),
                        "timed out waiting for a bridge command"
                    );
                }
            }
        }
    }

    fn sample_diagnostics() -> Diagnostics {
        Diagnostics {
            acquisition: AcquisitionDiagnostics {
                sensor_clock_us: Some(123),
                total_events: Some(10),
                positive_events: Some(6),
                negative_events: Some(4),
                total_rate_hz: Some(100.0),
                positive_rate_hz: Some(60.0),
                negative_rate_hz: Some(40.0),
                backlog: None,
                dropped_packets: None,
                dropped_packets_available: false,
                delivery_latency_ms: None,
                driver_status_available: false,
                representative_window: Some(
                    crate::capture_protocol::RepresentativeEventWindowDiagnostics {
                        bucket_duration_us: 200_000,
                        window_duration_us: 400_000,
                        total_events: 10,
                        positive_events: 6,
                        negative_events: 4,
                        total_rate_hz: 25.0,
                        positive_rate_hz: 15.0,
                        negative_rate_hz: 10.0,
                        buckets: vec![
                            crate::capture_protocol::RepresentativeEventWindowBucketDiagnostics {
                                start_us: 200_000,
                                total_events: 5,
                                positive_events: 3,
                                negative_events: 2,
                            },
                            crate::capture_protocol::RepresentativeEventWindowBucketDiagnostics {
                                start_us: 400_000,
                                total_events: 5,
                                positive_events: 3,
                                negative_events: 2,
                            },
                        ],
                    },
                ),
            },
            recording: RecordingDiagnostics {
                phase: Some(wire::RecordingPhase::Recording),
                path: Some("sample.mcap".to_owned()),
                bytes_written: Some(1),
                events_written: Some(2),
                triggers_written: Some(3),
                queue_bytes: Some(4),
                finalized: false,
                error: None,
                error_category: None,
                outcome: wire::RecordingOutcome::Unknown,
                raw_evidence: RawEvidenceDiagnostics::default(),
                derived_mcap: DerivedMcapDiagnostics {
                    piezo_samples_written: Some(9),
                    ..DerivedMcapDiagnostics::default()
                },
            },
            preview: PreviewDiagnostics {
                sequence: Some(7),
                fps: Some(60.0),
                accumulation_ms: Some(50),
                paused: false,
                skipped_batches: Some(1),
                processing_ms: Some(2.5),
                display_adjustment: None,
            },
            visualization: VisualizationDiagnostics {
                phase: Some(wire::VisualizationPhase::Connected),
                sampled_events: Some(3),
                skipped_batches: None,
                queue_bytes: Some(0),
                error: None,
            },
            piezo: capture_protocol_core::PiezoDiagnostics {
                phase: Some(wire::PiezoPhase::Streaming),
                port: Some("fixture-port".to_owned()),
                message: None,
                samples_received: Some(42),
            },
            session_generation: 11,
            diagnostic_sequence: 99,
        }
    }

    fn sample_snapshot() -> Snapshot {
        Snapshot {
            phase: Phase::Running,
            diagnostics: Some(sample_diagnostics()),
            stderr: "stderr-tail".to_owned(),
            session_errors: vec![
                crate::session_diagnostics::SessionDiagnostic::from_category(
                    crate::session_diagnostics::DiagnosticCategory::RecordingFinish,
                    "disk write failed",
                ),
            ],
            piezo_frame: Some(Arc::new(PiezoSignalFrame {
                sequence: 5,
                window_start_us: 0,
                window_end_us: 20_000,
                buckets: vec![
                    PiezoBucket {
                        start_us: 0,
                        min_mv: 10.0,
                        q1_mv: 15.0,
                        median_mv: 20.0,
                        q3_mv: 25.0,
                        max_mv: 30.0,
                        samples: 6,
                    },
                    PiezoBucket {
                        start_us: 10_000,
                        min_mv: 12.0,
                        q1_mv: 17.0,
                        median_mv: 22.0,
                        q3_mv: 27.0,
                        max_mv: 32.0,
                        samples: 6,
                    },
                ],
                stats: PiezoSignalStats {
                    median_mv: 21.0,
                    min_mv: 10.0,
                    max_mv: 32.0,
                    samples: 12,
                    duration_s: 0.02,
                },
                onsets: vec![1],
            })),
            hot_pixel: crate::process_supervisor::HotPixelBaselineState {
                latest_report: Some(crate::capture_protocol::HotPixelBaselineReport {
                    status: wire::HotPixelBaselineStatus::Completed,
                    generation: 41,
                    sensor_width: 1280,
                    sensor_height: 720,
                    start_sensor_time_us: 10,
                    end_sensor_time_us: 10_000_010,
                    window_duration_us: 10_000_000,
                    sampled_event_count: 1_000_000,
                    median_rate_hz: 2.5,
                    threshold_rate_hz: 250.0,
                    candidate_count: 1,
                    overflow_count: 0,
                    candidates: vec![crate::capture_protocol::HotPixelCandidateReport {
                        x: 1167,
                        y: 601,
                        event_count: 900_000,
                        rate_hz: 90_000.0,
                    }],
                    profile: crate::capture_protocol::HotPixelProfileState::Legacy,
                    pixel_mask: vec![0; 3],
                }),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn send_payload<W: Write>(writer: &mut W, payload: &[u8]) {
        writer
            .write_all(&(payload.len() as u32).to_le_bytes())
            .expect("agent bridge test operation");
        writer
            .write_all(payload)
            .expect("agent bridge test operation");
        writer.flush().expect("agent bridge test operation");
    }

    fn recv_message<R: Read>(reader: &mut R) -> BridgeMessage {
        let payload = read_frame(reader).expect("agent bridge test operation");
        serde_json::from_slice(&payload).expect("agent bridge test operation")
    }

    #[test]
    fn dto_extraction_preserves_unknowns_and_piezo_stats() {
        let absent = BridgeSnapshot::from_snapshot(
            &Snapshot::default(),
            None,
            None,
            BridgeBenchSnapshot::default(),
        );
        assert_eq!(absent.app.phase, BridgePhase::Idle);
        assert_eq!(absent.acquisition.sensor_clock_us, None);
        assert_eq!(absent.acquisition.representative_window, None);
        assert!(!absent.acquisition.dropped_packets_available);
        assert!(!absent.acquisition.driver_status_available);
        assert_eq!(absent.recording.outcome, BridgeRecordingOutcome::Unknown);
        assert_eq!(absent.recording.derived_mcap.piezo_samples_written, None);
        assert_eq!(absent.preview.frame, None);
        assert_eq!(absent.piezo.latest, None);
        assert_eq!(absent.piezo.samples_received, None);
        assert!(!absent.configuration.state_available);
        assert!(absent.recent_diagnostics.session_errors.is_empty());
        assert!(!absent.replay.ready);
        assert_eq!(absent.replay.generation, None);
        assert_eq!(absent.hot_pixel.latest_report, None);

        let present = BridgeSnapshot::from_snapshot(
            &sample_snapshot(),
            None,
            None,
            BridgeBenchSnapshot::default(),
        );
        assert_eq!(present.app.phase, BridgePhase::Running);
        assert_eq!(present.acquisition.sensor_clock_us, Some(123));
        let window = present
            .acquisition
            .representative_window
            .as_ref()
            .expect("representative window DTO");
        assert_eq!(window.window_duration_us, 400_000);
        assert_eq!(window.total_events, 10);
        assert_eq!(window.buckets.len(), 2);
        assert_eq!(
            present.recording.phase,
            Some(BridgeRecordingPhase::Recording)
        );
        assert_eq!(
            present.recording.derived_mcap.piezo_samples_written,
            Some(9)
        );
        assert_eq!(present.piezo.phase, Some(BridgePiezoPhase::Streaming));
        assert_eq!(present.piezo.samples_received, Some(42));
        let latest = present
            .piezo
            .latest
            .as_ref()
            .expect("agent bridge test operation");
        assert_eq!(latest.sequence, 5);
        assert_eq!(latest.bucket_count, 2);
        assert_eq!(latest.onset_bucket_start_us, vec![10_000]);
        assert_eq!(present.recent_diagnostics.stderr_tail, "stderr-tail");
        assert_eq!(
            present.recent_diagnostics.session_errors[0].severity,
            BridgeDiagnosticSeverity::DataIntegrity
        );
        let report = present
            .hot_pixel
            .latest_report
            .as_ref()
            .expect("agent bridge test operation");
        assert_eq!(report.generation, 41);
        assert_eq!(report.candidate_count, 1);
        assert_eq!(report.pixel_mask_word_count, 3);
        assert!(matches!(
            present.hot_pixel.calibration_status,
            BridgeHotPixelCalibrationStatus::Unavailable {
                reason: BridgeHotPixelCalibrationUnavailableReason::NoBaseline
            }
        ));
    }

    #[test]
    fn bridge_tool_mapping_covers_every_core_read_tool() {
        let expected = [
            (BridgeReadTool::Snapshot, "Snapshot"),
            (BridgeReadTool::Acquisition, "Acquisition"),
            (BridgeReadTool::Recording, "Recording"),
            (BridgeReadTool::Preview, "Preview"),
            (BridgeReadTool::Piezo, "Piezo"),
            (BridgeReadTool::Discovery, "Discovery"),
            (BridgeReadTool::Configuration, "Configuration"),
            (BridgeReadTool::RecentDiagnostics, "RecentDiagnostics"),
            (BridgeReadTool::Replay, "Replay"),
            (BridgeReadTool::HotPixel, "HotPixel"),
        ];
        for (core, encoded) in expected {
            let wire = BridgeTool::from_core(core);
            assert_eq!(wire.to_core(), core);
            assert_eq!(
                serde_json::to_value(wire).expect("wire tool value"),
                serde_json::json!(encoded)
            );
        }
        assert_eq!(
            expected.len(),
            app_service_core::bridge::BridgeReadTool::ALL.len()
        );
    }

    #[test]
    fn command_queue_round_trip_with_fake_executor_thread() {
        let queue = BridgeCommandQueue::new();
        let receiver = queue.enqueue(BridgeCommand::PausePreview);
        let executor_queue = queue.clone();
        let executor = thread::spawn(move || {
            let queued = executor_queue
                .take_next()
                .expect("queued command is available");
            assert_eq!(queued.command, BridgeCommand::PausePreview);
            queued.complete(true, "executed".to_owned());
        });
        let outcome = receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("agent bridge test operation");
        executor.join().expect("agent bridge test operation");
        assert_eq!(outcome.command, BridgeCommand::PausePreview);
        assert!(outcome.accepted);
        assert_eq!(outcome.message, "executed");
    }

    #[test]
    fn socket_round_trip_handles_malformed_requests_and_commands()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir().expect("agent bridge test operation");
        let socket_path = directory.path().join("bridge").join("bridge.sock");
        let supervisor = Supervisor::new();
        let commands = BridgeCommandQueue::new();
        let executor_queue = commands.clone();
        let executor = thread::spawn(move || {
            let queued = take_next_when_available(&executor_queue)
                .expect("executor received a bridge command");
            queued.complete(true, "executed".to_owned());
        });
        let bridge = AgentBridge::start(supervisor, socket_path.clone(), commands)
            .expect("agent bridge test operation");
        assert_eq!(
            std::fs::metadata(&socket_path)
                .expect("agent bridge test operation")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(socket_path.parent().expect("agent bridge test operation"))
                .expect("agent bridge test operation")
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let mut stream = UnixStream::connect(&socket_path).expect("agent bridge test operation");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("agent bridge test operation");
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .expect("agent bridge test operation");
        send_payload(&mut stream, b"not-json");
        match recv_message(&mut stream) {
            BridgeMessage::Response { id: 0, result } => match *result {
                Err(message) => assert!(message.contains("malformed bridge message")),
                Ok(_) => {
                    return Err(std::io::Error::other("expected malformed error response").into());
                }
            },
            other => {
                return Err(std::io::Error::other(format!(
                    "expected malformed error response, got {other:?}"
                ))
                .into());
            }
        }
        let request = BridgeMessage::Request {
            id: 42,
            tool: BridgeTool::Snapshot,
        };
        send_payload(
            &mut stream,
            &serde_json::to_vec(&request).expect("agent bridge test operation"),
        );
        let first_sequence = match recv_message(&mut stream) {
            BridgeMessage::Response { id: 42, result } => match *result {
                Ok(envelope) => {
                    assert!(envelope.bridge_sequence >= 1);
                    assert_eq!(envelope.snapshot.app.phase, BridgePhase::Idle);
                    assert_eq!(envelope.snapshot.piezo.latest, None);
                    envelope.bridge_sequence
                }
                Err(message) => {
                    return Err(std::io::Error::other(format!(
                        "expected snapshot response, got error {message}"
                    ))
                    .into());
                }
            },
            other => {
                return Err(std::io::Error::other(format!(
                    "expected snapshot response, got {other:?}"
                ))
                .into());
            }
        };
        let repeated_request = BridgeMessage::Request {
            id: 43,
            tool: BridgeTool::Snapshot,
        };
        send_payload(
            &mut stream,
            &serde_json::to_vec(&repeated_request).expect("agent bridge test operation"),
        );
        match recv_message(&mut stream) {
            BridgeMessage::Response { id: 43, result } => match *result {
                Ok(envelope) => assert_eq!(envelope.bridge_sequence, first_sequence),
                Err(message) => {
                    return Err(std::io::Error::other(format!(
                        "expected snapshot response, got error {message}"
                    ))
                    .into());
                }
            },
            other => {
                return Err(std::io::Error::other(format!(
                    "expected snapshot response, got {other:?}"
                ))
                .into());
            }
        }
        let command = BridgeMessage::Command {
            id: 7,
            command: BridgeCommand::PausePreview,
        };
        send_payload(
            &mut stream,
            &serde_json::to_vec(&command).expect("agent bridge test operation"),
        );
        match recv_message(&mut stream) {
            BridgeMessage::CommandResult { id: 7, outcome } => {
                assert!(outcome.accepted);
                assert_eq!(outcome.command, BridgeCommand::PausePreview);
                assert_eq!(outcome.message, "executed");
            }
            other => {
                return Err(std::io::Error::other(format!(
                    "expected command result, got {other:?}"
                ))
                .into());
            }
        }
        executor.join().expect("agent bridge test operation");
        drop(stream);
        drop(bridge);
        assert!(!socket_path.exists());
        Ok(())
    }

    #[test]
    fn bench_snapshot_serializes_setup_targets_and_darkening_stage() {
        let bench = BridgeBenchSnapshot {
            displays_required: true,
            auto_setup_enabled: true,
            configured_targets: BridgeBenchInstrumentTargets::Both,
            applied_targets: BridgeBenchInstrumentTargets::ScopeOnly,
            wavegen_setup: BridgeInstrumentSetup::Armed {
                applied_unix_ms: 1234,
            },
            scope_setup: BridgeInstrumentSetup::Staged {
                applied_unix_ms: 1234,
            },
            setup_generation: 3,
            applied_preset: Some(bridge_bench_preset(
                &native_instruments::BenchPreset::default(),
            )),
            preparation_stage: BridgeRecordingPreparationStage::DarkeningDisplays,
            recording_preparation: BridgeRecordingPreparation::DarkeningDisplays {
                destination: "trial.mcap".to_owned(),
            },
            wavegen: BridgeBenchInstrumentSnapshot {
                display: BridgeInstrumentDisplay::DarkConfirmed,
                setup: BridgeInstrumentSetup::Armed {
                    applied_unix_ms: 1234,
                },
                attributes: None,
            },
            scope: BridgeBenchInstrumentSnapshot {
                display: BridgeInstrumentDisplay::BlankedConfirmed,
                setup: BridgeInstrumentSetup::Staged {
                    applied_unix_ms: 1234,
                },
                attributes: None,
            },
        };
        let encoded = serde_json::to_string(&bench).expect("serialize bench snapshot");
        assert!(
            encoded.contains("\"preparation_stage\":\"darkening_displays\""),
            "{encoded}"
        );
        assert!(
            encoded.contains("\"configured_targets\":\"both\""),
            "{encoded}"
        );
        assert!(
            encoded.contains("\"applied_targets\":\"scope_only\""),
            "{encoded}"
        );
        let decoded: BridgeBenchSnapshot =
            serde_json::from_str(&encoded).expect("deserialize bench snapshot");
        assert_eq!(decoded, bench);
        let default_bench = BridgeBenchSnapshot::default();
        assert_eq!(
            default_bench.configured_targets,
            BridgeBenchInstrumentTargets::None
        );
        assert_eq!(
            default_bench.preparation_stage,
            BridgeRecordingPreparationStage::Idle
        );
        assert_eq!(default_bench.wavegen_setup, BridgeInstrumentSetup::Idle);
        assert_eq!(default_bench.scope_setup, BridgeInstrumentSetup::Idle);
    }
}
