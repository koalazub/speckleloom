use std::fmt;

use crate::clock::SimTime;
use crate::digest::{ConfigHash, TraceHash, sha256};
use crate::kernel::{ActorId, MessageId, WakeId, WakeReason};
use crate::oracles::{OracleId, OracleViolation};
use crate::plan::{
    AcquisitionFault, FaultSpec, MAX_TRACE_BYTES, MAX_TRACE_RECORDS, ReplayFault, ScenarioId,
    StorageFault, TraceLimits,
};
use crate::rng::SimSeed;
use crate::supervisor::{SupervisorFault, SupervisorOutcome};

pub const TRACE_SCHEMA_VERSION: u32 = 1;
pub const PROTOCOL_SCHEMA_VERSION: u32 = 1;
pub const BUILD_REVISION: &str = concat!("capture-sim/", env!("CARGO_PKG_VERSION"));

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TraceError {
    InvalidBuildRevision,
    InvalidRecordLimit { value: u64, maximum: u64 },
    InvalidByteLimit { value: u64, maximum: u64 },
    ByteBudgetTooSmall { minimum: u64, actual: u64 },
}

impl fmt::Display for TraceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBuildRevision => write!(formatter, "build revision is invalid"),
            Self::InvalidRecordLimit { value, maximum } => {
                write!(
                    formatter,
                    "trace record limit {value} is outside 1..={maximum}"
                )
            }
            Self::InvalidByteLimit { value, maximum } => {
                write!(
                    formatter,
                    "trace byte limit {value} is outside 1..={maximum}"
                )
            }
            Self::ByteBudgetTooSmall { minimum, actual } => {
                write!(
                    formatter,
                    "trace byte limit {actual} is below minimum {minimum}"
                )
            }
        }
    }
}

impl std::error::Error for TraceError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildRevision(String);

fn valid_revision_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'/' | b'+' | b'@')
}

impl BuildRevision {
    pub fn new(value: &str) -> Result<Self, TraceError> {
        if value.is_empty() || value.len() > 64 || !value.bytes().all(valid_revision_byte) {
            return Err(TraceError::InvalidBuildRevision);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn current() -> Self {
        Self(BUILD_REVISION.to_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceMetadata {
    pub trace_schema_version: u32,
    pub protocol_schema_version: u32,
    pub scenario: ScenarioId,
    pub seed: SimSeed,
    pub config_hash: ConfigHash,
    pub build_revision: BuildRevision,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestRejection {
    UnexpectedSequence,
    GenerationMismatch,
}

impl RequestRejection {
    pub const fn name(self) -> &'static str {
        match self {
            Self::UnexpectedSequence => "unexpected_sequence",
            Self::GenerationMismatch => "generation_mismatch",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponseRejection {
    UnknownSequence,
    DuplicateResponse,
}

impl ResponseRejection {
    pub const fn name(self) -> &'static str {
        match self {
            Self::UnknownSequence => "unknown_sequence",
            Self::DuplicateResponse => "duplicate_response",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayLifecycleState {
    Created,
    Ready,
    Playing,
    Paused,
    Finalizing,
    Finalized,
    Failed,
}

impl ReplayLifecycleState {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Ready => "ready",
            Self::Playing => "playing",
            Self::Paused => "paused",
            Self::Finalizing => "finalizing",
            Self::Finalized => "finalized",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayOperationTrace {
    SetPlayback,
    SetRate,
    Seek,
    StepBackward,
    StepForward,
    SetInPoint,
    SetOutPoint,
    SetRange,
    SelectRange,
    SetFilters,
    SetBypass,
    ResetFilters,
    ExportClip,
    SetPlaybackLoop,
    RelocateSource,
}

impl ReplayOperationTrace {
    pub const fn name(self) -> &'static str {
        match self {
            Self::SetPlayback => "set_playback",
            Self::SetRate => "set_rate",
            Self::Seek => "seek",
            Self::StepBackward => "step_backward",
            Self::StepForward => "step_forward",
            Self::SetInPoint => "set_in_point",
            Self::SetOutPoint => "set_out_point",
            Self::SetRange => "set_range",
            Self::SelectRange => "select_range",
            Self::SetFilters => "set_filters",
            Self::SetBypass => "set_bypass",
            Self::ResetFilters => "reset_filters",
            Self::ExportClip => "export_clip",
            Self::SetPlaybackLoop => "set_playback_loop",
            Self::RelocateSource => "relocate_source",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayCommandOutcome {
    Applied,
    Rejected,
    Failed,
}

impl ReplayCommandOutcome {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::Rejected => "rejected",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayDecodeFaultKind {
    Malformed,
    Truncated,
    Oversized,
    UnknownEnum,
    UnsupportedPayload,
}

impl ReplayDecodeFaultKind {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Malformed => "malformed",
            Self::Truncated => "truncated",
            Self::Oversized => "oversized",
            Self::UnknownEnum => "unknown_enum",
            Self::UnsupportedPayload => "unsupported_payload",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayExportTracePhase {
    Started,
    Progress,
    Completed,
    Cancelled,
    CancelledRequested,
    Failed,
    LateCompletionIgnored,
}

impl ReplayExportTracePhase {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::Progress => "progress",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::CancelledRequested => "cancel_requested",
            Self::Failed => "failed",
            Self::LateCompletionIgnored => "late_completion_ignored",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayOutputTraceKind {
    Control,
    Frame,
    Piezo,
    Lvdt,
}

impl ReplayOutputTraceKind {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Control => "control",
            Self::Frame => "frame",
            Self::Piezo => "piezo",
            Self::Lvdt => "lvdt",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayOutputFailureKind {
    Stalled,
    BrokenPipe,
    QueueFull,
    ByteLimitExceeded,
    Closed,
}

impl ReplayOutputFailureKind {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Stalled => "stalled",
            Self::BrokenPipe => "broken_pipe",
            Self::QueueFull => "queue_full",
            Self::ByteLimitExceeded => "byte_limit_exceeded",
            Self::Closed => "closed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayFinalizationOutcome {
    Clean,
    Failed,
}

impl ReplayFinalizationOutcome {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayOutputTraceEvent {
    Enqueued {
        kind: ReplayOutputTraceKind,
        bytes: u64,
        control_count: u64,
        control_bytes: u64,
        frame_pending: bool,
        piezo_pending: bool,
        lvdt_pending: bool,
        dropped_frames: u64,
    },
    Discarded {
        control_count: u64,
        control_bytes: u64,
        frame_pending: bool,
        piezo_pending: bool,
        lvdt_pending: bool,
        dropped_frames: u64,
    },
    Written {
        kind: ReplayOutputTraceKind,
        bytes: u64,
    },
    Closed {
        control_count: u64,
        control_bytes: u64,
        frame_pending: bool,
        piezo_pending: bool,
        lvdt_pending: bool,
        failed: bool,
    },
    Failed {
        failure: ReplayOutputFailureKind,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayTraceEvent {
    Lifecycle {
        state: ReplayLifecycleState,
    },
    Limits {
        control_count_limit: u64,
        control_byte_limit: u64,
        frame_interval_ns: u64,
    },
    CommandOutcome {
        sequence: u64,
        operation: ReplayOperationTrace,
        outcome: ReplayCommandOutcome,
    },
    CommandSent {
        sequence: u64,
        operation: ReplayOperationTrace,
    },
    DecodeRejected {
        kind: ReplayDecodeFaultKind,
        fatal: bool,
    },
    BatchAccepted {
        events: u64,
        triggers: u64,
        sensor_clock_us: u64,
        cursor_us: u64,
    },
    FilterApplied {
        input_events: u64,
        retained_events: u64,
        bypassed: bool,
    },
    FrameEmitted {
        sensor_clock_us: u64,
        immediate: bool,
        frame_interval_ns: u64,
        dropped_frames: u64,
    },
    Diagnostics {
        sequence: u64,
        total_events: u64,
        total_triggers: u64,
    },
    Export {
        request_id: u64,
        phase: ReplayExportTracePhase,
    },
    Output {
        event: ReplayOutputTraceEvent,
    },
    Relocation {
        accepted: bool,
    },
    LoopRestarted {
        start_us: u64,
    },
    FaultApplied {
        kind: ReplayFault,
    },
    Finalized {
        total_events: u64,
        total_triggers: u64,
        outcome: ReplayFinalizationOutcome,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceTraceInput {
    Session,
    Calibration,
    Hardware,
    Settings,
    Command,
    Submit,
    BridgeCall,
    Voice,
    Drain,
    Confirm,
    Reject,
    Preparation,
    PreparationFailure,
    PreparationRetry,
    NoticePublish,
    NoticeDismiss,
    BridgeClosed,
}

impl ServiceTraceInput {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Calibration => "calibration",
            Self::Hardware => "hardware",
            Self::Settings => "settings",
            Self::Command => "command",
            Self::Submit => "submit",
            Self::BridgeCall => "bridge_call",
            Self::Voice => "voice",
            Self::Drain => "drain",
            Self::Confirm => "confirm",
            Self::Reject => "reject",
            Self::Preparation => "preparation",
            Self::PreparationFailure => "preparation_failure",
            Self::PreparationRetry => "preparation_retry",
            Self::NoticePublish => "notice_publish",
            Self::NoticeDismiss => "notice_dismiss",
            Self::BridgeClosed => "bridge_closed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceTraceOutcome {
    NoChange,
    Rejected,
    Queued,
    Dispatched,
    Settled,
    CommandRejected,
    RecordingStarted,
    RecordingStopped,
    ContextInvalidated,
    HardwareReconciled,
    SettingsChanged,
    BridgeSnapshot,
    BridgeClosed,
    VoiceIgnored,
    NoticePublished,
    NoticeDeduplicated,
    NoticeDismissed,
    PreparationAdvanced,
    PreparationFailed,
    PreparationRetried,
}

impl ServiceTraceOutcome {
    pub const fn name(self) -> &'static str {
        match self {
            Self::NoChange => "no_change",
            Self::Rejected => "rejected",
            Self::Queued => "queued",
            Self::Dispatched => "dispatched",
            Self::Settled => "settled",
            Self::CommandRejected => "command_rejected",
            Self::RecordingStarted => "recording_started",
            Self::RecordingStopped => "recording_stopped",
            Self::ContextInvalidated => "context_invalidated",
            Self::HardwareReconciled => "hardware_reconciled",
            Self::SettingsChanged => "settings_changed",
            Self::BridgeSnapshot => "bridge_snapshot",
            Self::BridgeClosed => "bridge_closed",
            Self::VoiceIgnored => "voice_ignored",
            Self::NoticePublished => "notice_published",
            Self::NoticeDeduplicated => "notice_deduplicated",
            Self::NoticeDismissed => "notice_dismissed",
            Self::PreparationAdvanced => "preparation_advanced",
            Self::PreparationFailed => "preparation_failed",
            Self::PreparationRetried => "preparation_retried",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServiceTraceEvent {
    pub step: u32,
    pub input: ServiceTraceInput,
    pub outcome: ServiceTraceOutcome,
    pub detail: u32,
    pub sequence: u64,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcquisitionCameraAction {
    Enumerate,
    Enumerated,
    WaitingForDevice,
    Opening,
    Opened,
    RetryScheduled,
    FailedClosed,
    HotplugDetached,
    SessionClosed,
    RetryRecovered,
    Reopened,
}

impl AcquisitionCameraAction {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Enumerate => "enumerate",
            Self::Enumerated => "enumerated",
            Self::WaitingForDevice => "waiting_for_device",
            Self::Opening => "opening",
            Self::Opened => "opened",
            Self::RetryScheduled => "retry_scheduled",
            Self::FailedClosed => "failed_closed",
            Self::HotplugDetached => "hotplug_detached",
            Self::SessionClosed => "session_closed",
            Self::RetryRecovered => "retry_recovered",
            Self::Reopened => "reopened",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcquisitionConfigurationDecision {
    RejectedInvalid,
    RejectedStaleGeneration,
    RejectedStaleTicket,
    Quarantined,
    BeginSensorApply,
    DriverCallReturned,
    ReopenedReadback,
}

impl AcquisitionConfigurationDecision {
    pub const fn name(self) -> &'static str {
        match self {
            Self::RejectedInvalid => "rejected_invalid",
            Self::RejectedStaleGeneration => "rejected_stale_generation",
            Self::RejectedStaleTicket => "rejected_stale_ticket",
            Self::Quarantined => "quarantined",
            Self::BeginSensorApply => "begin_sensor_apply",
            Self::DriverCallReturned => "driver_call_returned",
            Self::ReopenedReadback => "reopened_readback",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcquisitionRecordingState {
    Idle,
    Starting,
    Recording,
    Flushing,
    Completed,
    Failed,
}

impl AcquisitionRecordingState {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Starting => "starting",
            Self::Recording => "recording",
            Self::Flushing => "flushing",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcquisitionStartFailure {
    Destination,
    RecordingPhase,
    CaptureAdmission,
    Configuration,
}

impl AcquisitionStartFailure {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Destination => "destination",
            Self::RecordingPhase => "recording_phase",
            Self::CaptureAdmission => "capture_admission",
            Self::Configuration => "configuration",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcquisitionBatchOutcome {
    Accepted {
        recorded: bool,
        preview_routed: bool,
        diagnostics: bool,
    },
    RejectedClockRegression,
    RejectedInvalid,
}

impl AcquisitionBatchOutcome {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Accepted { .. } => "accepted",
            Self::RejectedClockRegression => "rejected_clock_regression",
            Self::RejectedInvalid => "rejected_invalid",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcquisitionPiezoOutcome {
    RawQueued,
    DerivedQueued,
    Ignored,
    RawQueueOverflow,
    DerivedQueueOverflow,
    SpoolFailed,
}

impl AcquisitionPiezoOutcome {
    pub const fn name(self) -> &'static str {
        match self {
            Self::RawQueued => "raw_queued",
            Self::DerivedQueued => "derived_queued",
            Self::Ignored => "ignored",
            Self::RawQueueOverflow => "raw_queue_overflow",
            Self::DerivedQueueOverflow => "derived_queue_overflow",
            Self::SpoolFailed => "spool_failed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AcquisitionChannel {
    RawEvidence,
    DerivedMcap,
    PiezoSpool,
    Preview,
    Rerun,
    Diagnostics,
    Output,
    PiezoInput,
}

impl AcquisitionChannel {
    pub const fn name(self) -> &'static str {
        match self {
            Self::RawEvidence => "raw_evidence",
            Self::DerivedMcap => "derived_mcap",
            Self::PiezoSpool => "piezo_spool",
            Self::Preview => "preview",
            Self::Rerun => "rerun",
            Self::Diagnostics => "diagnostics",
            Self::Output => "output",
            Self::PiezoInput => "piezo_input",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcquisitionChannelHealth {
    Healthy,
    Failed,
    Unavailable,
    Recovering,
}

impl AcquisitionChannelHealth {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Failed => "failed",
            Self::Unavailable => "unavailable",
            Self::Recovering => "recovering",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcquisitionPreviewState {
    Live,
    Paused,
    Failed,
    Frame,
}

impl AcquisitionPreviewState {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Paused => "paused",
            Self::Failed => "failed",
            Self::Frame => "frame",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcquisitionRerunState {
    Disabled,
    Connecting,
    Connected,
    Failed,
}

impl AcquisitionRerunState {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Connecting => "connecting",
            Self::Connected => "connected",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcquisitionHotPixelStatus {
    Idle,
    Running,
    Completed,
    Cancelled,
    Rejected,
}

impl AcquisitionHotPixelStatus {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Rejected => "rejected",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcquisitionTraceEvent {
    Camera {
        action: AcquisitionCameraAction,
        generation: u64,
        devices: u64,
        attempt: u32,
    },
    Configuration {
        decision: AcquisitionConfigurationDecision,
        request_id: u64,
        session_generation: u64,
    },
    Recording {
        state: AcquisitionRecordingState,
        epoch: u64,
    },
    StartRejected {
        failure: AcquisitionStartFailure,
    },
    Batch {
        sensor_clock_us: u64,
        events: u64,
        triggers: u64,
        outcome: AcquisitionBatchOutcome,
    },
    Piezo {
        samples: u64,
        outcome: AcquisitionPiezoOutcome,
    },
    Channel {
        channel: AcquisitionChannel,
        health: AcquisitionChannelHealth,
    },
    Preview {
        state: AcquisitionPreviewState,
        sequence: u64,
        interval_ns: u64,
        skipped_batches: u64,
        pending_bytes: u64,
        pending_limit: u64,
        immediate: bool,
    },
    Rerun {
        state: AcquisitionRerunState,
        sampled_events: u64,
        skipped_batches: u64,
        queue_bytes: u64,
        queue_limit: u64,
    },
    HotPixel {
        status: AcquisitionHotPixelStatus,
        generation: u64,
        candidates: u32,
        mask_words: u64,
        evidence_available: bool,
    },
    Bounds {
        channel: AcquisitionChannel,
        bytes: u64,
        byte_limit: u64,
        count: u64,
        count_limit: u64,
    },
    Fault {
        fault: AcquisitionFault,
        recovered: bool,
    },
    Finalize {
        raw_complete: bool,
        derived_complete: bool,
        queue_empty: bool,
        admitted_events: u64,
        admitted_triggers: u64,
        admitted_piezo: u64,
        derived_events: u64,
        derived_triggers: u64,
        derived_piezo: u64,
        raw_blocks_admitted: u64,
        raw_blocks_written: u64,
    },
    Shutdown {
        preview_closed: bool,
        rerun_closed: bool,
        queue_empty: bool,
        failed_channels: u64,
        total_channels: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SupervisorTraceEvent {
    Spec {
        seed: u64,
        fault: SupervisorFault,
    },
    Outcome {
        outcome: SupervisorOutcome,
        steps: u32,
        virtual_time_ns: u64,
    },
    Commands {
        count: u64,
        delivered: u64,
        failed: u64,
    },
    Cleanup {
        stages: u64,
        effects: u64,
        escalations: u32,
        poisoned: bool,
    },
    Process {
        reaped: u64,
    },
    Protocol {
        failures: u64,
        stale_rejections: u64,
        duplicate_rejections: u64,
        session_errors: u64,
    },
    Wakes {
        signals: u64,
        takes: u64,
        notifications: u64,
    },
    Output {
        stdout_peak_bytes: u64,
        stdout_rejected_bytes: u64,
        stderr_bytes: u64,
        stderr_dropped: u64,
    },
    SlowConsumer {
        latched: bool,
    },
    SessionErrors {
        count: u64,
    },
    Verified {
        verified: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StorageTracePhase {
    Prepare,
    RawEvt3,
    McapRecording,
    DerivedMcap,
    NativeRrd,
    StagedRrd,
    ExportDirectory,
    PiezoSpool,
    Settings,
    ReplayIndex,
    ClipExport,
    Quarantine,
    CrashRecovery,
    StorageFault,
    Accounting,
    Finalize,
}

impl StorageTracePhase {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Prepare => "prepare",
            Self::RawEvt3 => "raw_evt3",
            Self::McapRecording => "mcap_recording",
            Self::DerivedMcap => "derived_mcap",
            Self::NativeRrd => "native_rrd",
            Self::StagedRrd => "staged_rrd",
            Self::ExportDirectory => "export_directory",
            Self::PiezoSpool => "piezo_spool",
            Self::Settings => "settings",
            Self::ReplayIndex => "replay_index",
            Self::ClipExport => "clip_export",
            Self::Quarantine => "quarantine",
            Self::CrashRecovery => "crash_recovery",
            Self::StorageFault => "storage_fault",
            Self::Accounting => "accounting",
            Self::Finalize => "finalize",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageTraceOutcome {
    Completed,
    Recovered,
    Quarantined,
    NotRequested,
}

impl StorageTraceOutcome {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Recovered => "recovered",
            Self::Quarantined => "quarantined",
            Self::NotRequested => "not_requested",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageTraceEvent {
    Phase {
        phase: StorageTracePhase,
        outcome: StorageTraceOutcome,
        bytes: u64,
        entries: u64,
    },
    Crash {
        discarded_handles: u64,
        discarded_files: u64,
        discarded_bytes: u64,
        truncated_files: u64,
        lost_volatile_bytes: u64,
        durable_artifacts: u64,
        verified: bool,
    },
    Fault {
        fault: StorageFault,
        injected: bool,
        recovered: bool,
        durable_after: bool,
    },
    Accounting {
        total_file_bytes: u64,
        durable_file_bytes: u64,
        peak_file_bytes: u64,
        capacity_bytes: u64,
        open_handles: u64,
        handle_limit: u64,
        nodes: u64,
        node_limit: u64,
        history_dropped: u64,
    },
    Finalize {
        artifacts: u64,
        faults_recovered: u64,
        verified: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceEventKind {
    WakeScheduled {
        wake_id: WakeId,
        actor: ActorId,
        deadline: SimTime,
        reason: WakeReason,
    },
    WakeCanceled {
        wake_id: WakeId,
        actor: ActorId,
        deadline: SimTime,
        reason: WakeReason,
    },
    WakeFired {
        wake_id: WakeId,
        actor: ActorId,
        deadline: SimTime,
        reason: WakeReason,
    },
    FaultInjected {
        index: u32,
        fault: FaultSpec,
    },
    MessageSent {
        message_id: MessageId,
        from: ActorId,
        to: ActorId,
        sequence: u64,
        generation: u64,
        payload_bytes: u64,
    },
    MessageDelivered {
        message_id: MessageId,
        from: ActorId,
        to: ActorId,
        sequence: u64,
        generation: u64,
        payload_bytes: u64,
    },
    MessageDropped {
        message_id: MessageId,
        from: ActorId,
        to: ActorId,
        sequence: u64,
        payload_bytes: u64,
    },
    MessageDuplicated {
        original_id: MessageId,
        duplicate_id: MessageId,
        from: ActorId,
        to: ActorId,
        sequence: u64,
        payload_bytes: u64,
    },
    MessageCorrupted {
        message_id: MessageId,
        original_sequence: u64,
        corrupted_sequence: u64,
    },
    RequestIssued {
        actor: ActorId,
        sequence: u64,
        payload_bytes: u64,
    },
    RequestRetried {
        actor: ActorId,
        sequence: u64,
        attempt: u32,
    },
    RequestAccepted {
        actor: ActorId,
        sequence: u64,
        payload_bytes: u64,
    },
    RequestRejected {
        actor: ActorId,
        sequence: u64,
        rejection: RequestRejection,
    },
    ResponseAccepted {
        actor: ActorId,
        sequence: u64,
        payload_bytes: u64,
    },
    ResponseRejected {
        actor: ActorId,
        sequence: u64,
        rejection: ResponseRejection,
    },
    OracleFailed {
        oracle: OracleId,
        violation: OracleViolation,
    },
    Replay {
        actor: ActorId,
        event: ReplayTraceEvent,
    },
    Service {
        actor: ActorId,
        event: ServiceTraceEvent,
    },
    Acquisition {
        actor: ActorId,
        event: AcquisitionTraceEvent,
    },
    Supervisor {
        actor: ActorId,
        event: SupervisorTraceEvent,
    },
    Storage {
        actor: ActorId,
        event: StorageTraceEvent,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TraceRecord {
    pub sequence: u64,
    pub time: SimTime,
    pub event: TraceEventKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceStatus {
    Passed,
    Failed,
}

impl TraceStatus {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TraceFooter {
    pub steps: u64,
    pub final_time: SimTime,
    pub status: TraceStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct TraceStats {
    pub total_records: u64,
    pub stored_records: u64,
    pub dropped_records: u64,
    pub stored_bytes: u64,
    pub dropped_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceArtifact {
    pub bytes: Vec<u8>,
    pub hash: TraceHash,
    pub stats: TraceStats,
}

fn push_u64(output: &mut Vec<u8>, value: u64) {
    let mut buffer = [0u8; 20];
    let mut remaining = value;
    let mut digits = 0_usize;
    for slot in buffer.iter_mut().rev() {
        *slot = b'0' + (remaining % 10) as u8;
        remaining /= 10;
        digits += 1;
        if remaining == 0 {
            break;
        }
    }
    let start = buffer.len().saturating_sub(digits);
    output.extend(buffer.iter().skip(start).copied());
}

fn push_key_u64(output: &mut Vec<u8>, key: &str, value: u64) {
    output.push(b' ');
    output.extend_from_slice(key.as_bytes());
    output.push(b'=');
    push_u64(output, value);
}

fn push_key_token(output: &mut Vec<u8>, key: &str, token: &str) {
    output.push(b' ');
    output.extend_from_slice(key.as_bytes());
    output.push(b'=');
    output.extend_from_slice(token.as_bytes());
}

fn encode_header(metadata: &TraceMetadata, output: &mut Vec<u8>) {
    output.extend_from_slice(b"capture-sim-trace ");
    push_u64(output, metadata.trace_schema_version as u64);
    output.push(b'\n');
    output.extend_from_slice(b"meta");
    push_key_u64(output, "trace_schema", metadata.trace_schema_version as u64);
    push_key_u64(
        output,
        "protocol_schema",
        metadata.protocol_schema_version as u64,
    );
    push_key_token(output, "scenario", metadata.scenario.name());
    push_key_u64(output, "seed", metadata.seed.value());
    let config_hex = metadata.config_hash.to_hex();
    push_key_token(output, "config_sha256", &config_hex);
    push_key_token(output, "build", metadata.build_revision.as_str());
    output.push(b'\n');
}

fn encode_fault(output: &mut Vec<u8>, fault: FaultSpec) {
    output.extend_from_slice(b"fault_injected");
    match fault {
        FaultSpec::DelayWake {
            actor,
            ordinal,
            delay_ns,
        } => {
            output.extend_from_slice(b" kind=delay_wake");
            push_key_u64(output, "actor", actor.raw() as u64);
            push_key_u64(output, "ordinal", ordinal as u64);
            push_key_u64(output, "delay_ns", delay_ns);
        }
        FaultSpec::StallWake { actor, ordinal } => {
            output.extend_from_slice(b" kind=stall_wake");
            push_key_u64(output, "actor", actor.raw() as u64);
            push_key_u64(output, "ordinal", ordinal as u64);
        }
        FaultSpec::DropMessage { ordinal } => {
            output.extend_from_slice(b" kind=drop_message");
            push_key_u64(output, "ordinal", ordinal as u64);
        }
        FaultSpec::DuplicateMessage { ordinal } => {
            output.extend_from_slice(b" kind=duplicate_message");
            push_key_u64(output, "ordinal", ordinal as u64);
        }
        FaultSpec::CorruptSequence { ordinal, delta } => {
            output.extend_from_slice(b" kind=corrupt_sequence");
            push_key_u64(output, "ordinal", ordinal as u64);
            push_key_u64(output, "delta", delta as u64);
        }
        FaultSpec::Replay { ordinal, fault } => {
            output.extend_from_slice(b" kind=replay_fault");
            push_key_u64(output, "ordinal", ordinal as u64);
            push_key_token(output, "fault", fault.name());
        }
        FaultSpec::Acquisition { ordinal, fault } => {
            output.extend_from_slice(b" kind=acquisition_fault");
            push_key_u64(output, "ordinal", ordinal as u64);
            push_key_token(output, "fault", fault.name());
        }
        FaultSpec::Supervisor { fault } => {
            output.extend_from_slice(b" kind=supervisor_fault");
            push_key_token(output, "fault", fault.name());
        }
        FaultSpec::Storage { ordinal, fault } => {
            output.extend_from_slice(b" kind=storage_fault");
            push_key_u64(output, "ordinal", ordinal as u64);
            push_key_token(output, "fault", fault.name());
        }
    }
}

fn encode_replay_output_event(output: &mut Vec<u8>, event: ReplayOutputTraceEvent) {
    match event {
        ReplayOutputTraceEvent::Enqueued {
            kind,
            bytes,
            control_count,
            control_bytes,
            frame_pending,
            piezo_pending,
            lvdt_pending,
            dropped_frames,
        } => {
            push_key_token(output, "output", "enqueued");
            push_key_token(output, "packet", kind.name());
            push_key_u64(output, "bytes", bytes);
            push_key_u64(output, "control_count", control_count);
            push_key_u64(output, "control_bytes", control_bytes);
            push_key_u64(output, "frame_pending", u64::from(frame_pending));
            push_key_u64(output, "piezo_pending", u64::from(piezo_pending));
            push_key_u64(output, "lvdt_pending", u64::from(lvdt_pending));
            push_key_u64(output, "dropped_frames", dropped_frames);
        }
        ReplayOutputTraceEvent::Discarded {
            control_count,
            control_bytes,
            frame_pending,
            piezo_pending,
            lvdt_pending,
            dropped_frames,
        } => {
            push_key_token(output, "output", "discarded");
            push_key_u64(output, "control_count", control_count);
            push_key_u64(output, "control_bytes", control_bytes);
            push_key_u64(output, "frame_pending", u64::from(frame_pending));
            push_key_u64(output, "piezo_pending", u64::from(piezo_pending));
            push_key_u64(output, "lvdt_pending", u64::from(lvdt_pending));
            push_key_u64(output, "dropped_frames", dropped_frames);
        }
        ReplayOutputTraceEvent::Written { kind, bytes } => {
            push_key_token(output, "output", "written");
            push_key_token(output, "packet", kind.name());
            push_key_u64(output, "bytes", bytes);
        }
        ReplayOutputTraceEvent::Closed {
            control_count,
            control_bytes,
            frame_pending,
            piezo_pending,
            lvdt_pending,
            failed,
        } => {
            push_key_token(output, "output", "closed");
            push_key_u64(output, "control_count", control_count);
            push_key_u64(output, "control_bytes", control_bytes);
            push_key_u64(output, "frame_pending", u64::from(frame_pending));
            push_key_u64(output, "piezo_pending", u64::from(piezo_pending));
            push_key_u64(output, "lvdt_pending", u64::from(lvdt_pending));
            push_key_u64(output, "failed", u64::from(failed));
        }
        ReplayOutputTraceEvent::Failed { failure } => {
            push_key_token(output, "output", "failed");
            push_key_token(output, "failure", failure.name());
        }
    }
}

fn encode_replay_event(output: &mut Vec<u8>, event: ReplayTraceEvent) {
    match event {
        ReplayTraceEvent::Lifecycle { state } => {
            push_key_token(output, "event", "lifecycle");
            push_key_token(output, "state", state.name());
        }
        ReplayTraceEvent::Limits {
            control_count_limit,
            control_byte_limit,
            frame_interval_ns,
        } => {
            push_key_token(output, "event", "limits");
            push_key_u64(output, "control_count_limit", control_count_limit);
            push_key_u64(output, "control_byte_limit", control_byte_limit);
            push_key_u64(output, "frame_interval_ns", frame_interval_ns);
        }
        ReplayTraceEvent::CommandOutcome {
            sequence,
            operation,
            outcome,
        } => {
            push_key_token(output, "event", "command");
            push_key_u64(output, "sequence", sequence);
            push_key_token(output, "operation", operation.name());
            push_key_token(output, "outcome", outcome.name());
        }
        ReplayTraceEvent::CommandSent {
            sequence,
            operation,
        } => {
            push_key_token(output, "event", "command_sent");
            push_key_u64(output, "sequence", sequence);
            push_key_token(output, "operation", operation.name());
        }
        ReplayTraceEvent::DecodeRejected { kind, fatal } => {
            push_key_token(output, "event", "decode_rejected");
            push_key_token(output, "kind", kind.name());
            push_key_u64(output, "fatal", u64::from(fatal));
        }
        ReplayTraceEvent::BatchAccepted {
            events,
            triggers,
            sensor_clock_us,
            cursor_us,
        } => {
            push_key_token(output, "event", "batch");
            push_key_u64(output, "events", events);
            push_key_u64(output, "triggers", triggers);
            push_key_u64(output, "sensor_clock_us", sensor_clock_us);
            push_key_u64(output, "cursor_us", cursor_us);
        }
        ReplayTraceEvent::FilterApplied {
            input_events,
            retained_events,
            bypassed,
        } => {
            push_key_token(output, "event", "filter");
            push_key_u64(output, "input_events", input_events);
            push_key_u64(output, "retained_events", retained_events);
            push_key_u64(output, "bypassed", u64::from(bypassed));
        }
        ReplayTraceEvent::FrameEmitted {
            sensor_clock_us,
            immediate,
            frame_interval_ns,
            dropped_frames,
        } => {
            push_key_token(output, "event", "frame");
            push_key_u64(output, "sensor_clock_us", sensor_clock_us);
            push_key_u64(output, "immediate", u64::from(immediate));
            push_key_u64(output, "frame_interval_ns", frame_interval_ns);
            push_key_u64(output, "dropped_frames", dropped_frames);
        }
        ReplayTraceEvent::Diagnostics {
            sequence,
            total_events,
            total_triggers,
        } => {
            push_key_token(output, "event", "diagnostics");
            push_key_u64(output, "sequence", sequence);
            push_key_u64(output, "total_events", total_events);
            push_key_u64(output, "total_triggers", total_triggers);
        }
        ReplayTraceEvent::Export { request_id, phase } => {
            push_key_token(output, "event", "export");
            push_key_u64(output, "request_id", request_id);
            push_key_token(output, "phase", phase.name());
        }
        ReplayTraceEvent::Output { event } => {
            push_key_token(output, "event", "output");
            encode_replay_output_event(output, event);
        }
        ReplayTraceEvent::Relocation { accepted } => {
            push_key_token(output, "event", "relocation");
            push_key_u64(output, "accepted", u64::from(accepted));
        }
        ReplayTraceEvent::LoopRestarted { start_us } => {
            push_key_token(output, "event", "loop_restarted");
            push_key_u64(output, "start_us", start_us);
        }
        ReplayTraceEvent::FaultApplied { kind } => {
            push_key_token(output, "event", "fault_applied");
            push_key_token(output, "fault", kind.name());
        }
        ReplayTraceEvent::Finalized {
            total_events,
            total_triggers,
            outcome,
        } => {
            push_key_token(output, "event", "finalized");
            push_key_u64(output, "total_events", total_events);
            push_key_u64(output, "total_triggers", total_triggers);
            push_key_token(output, "outcome", outcome.name());
        }
    }
}

fn encode_service_event(output: &mut Vec<u8>, event: ServiceTraceEvent) {
    push_key_u64(output, "step", event.step as u64);
    push_key_token(output, "input", event.input.name());
    push_key_token(output, "outcome", event.outcome.name());
    push_key_u64(output, "detail", event.detail as u64);
    push_key_u64(output, "sequence", event.sequence);
    push_key_u64(output, "generation", event.generation);
}

fn encode_acquisition_event(output: &mut Vec<u8>, event: AcquisitionTraceEvent) {
    match event {
        AcquisitionTraceEvent::Camera {
            action,
            generation,
            devices,
            attempt,
        } => {
            push_key_token(output, "event", "camera");
            push_key_token(output, "action", action.name());
            push_key_u64(output, "generation", generation);
            push_key_u64(output, "devices", devices);
            push_key_u64(output, "attempt", attempt as u64);
        }
        AcquisitionTraceEvent::Configuration {
            decision,
            request_id,
            session_generation,
        } => {
            push_key_token(output, "event", "configuration");
            push_key_token(output, "decision", decision.name());
            push_key_u64(output, "request_id", request_id);
            push_key_u64(output, "session_generation", session_generation);
        }
        AcquisitionTraceEvent::Recording { state, epoch } => {
            push_key_token(output, "event", "recording");
            push_key_token(output, "state", state.name());
            push_key_u64(output, "epoch", epoch);
        }
        AcquisitionTraceEvent::StartRejected { failure } => {
            push_key_token(output, "event", "start_rejected");
            push_key_token(output, "reason", failure.name());
        }
        AcquisitionTraceEvent::Batch {
            sensor_clock_us,
            events,
            triggers,
            outcome,
        } => {
            push_key_token(output, "event", "batch");
            push_key_u64(output, "sensor_clock_us", sensor_clock_us);
            push_key_u64(output, "events", events);
            push_key_u64(output, "triggers", triggers);
            push_key_token(output, "outcome", outcome.name());
            if let AcquisitionBatchOutcome::Accepted {
                recorded,
                preview_routed,
                diagnostics,
            } = outcome
            {
                push_key_u64(output, "recorded", u64::from(recorded));
                push_key_u64(output, "preview_routed", u64::from(preview_routed));
                push_key_u64(output, "diagnostics", u64::from(diagnostics));
            }
        }
        AcquisitionTraceEvent::Piezo { samples, outcome } => {
            push_key_token(output, "event", "piezo");
            push_key_u64(output, "samples", samples);
            push_key_token(output, "outcome", outcome.name());
        }
        AcquisitionTraceEvent::Channel { channel, health } => {
            push_key_token(output, "event", "channel");
            push_key_token(output, "channel", channel.name());
            push_key_token(output, "health", health.name());
        }
        AcquisitionTraceEvent::Preview {
            state,
            sequence,
            interval_ns,
            skipped_batches,
            pending_bytes,
            pending_limit,
            immediate,
        } => {
            push_key_token(output, "event", "preview");
            push_key_token(output, "state", state.name());
            push_key_u64(output, "sequence", sequence);
            push_key_u64(output, "interval_ns", interval_ns);
            push_key_u64(output, "skipped_batches", skipped_batches);
            push_key_u64(output, "pending_bytes", pending_bytes);
            push_key_u64(output, "pending_limit", pending_limit);
            push_key_u64(output, "immediate", u64::from(immediate));
        }
        AcquisitionTraceEvent::Rerun {
            state,
            sampled_events,
            skipped_batches,
            queue_bytes,
            queue_limit,
        } => {
            push_key_token(output, "event", "rerun");
            push_key_token(output, "state", state.name());
            push_key_u64(output, "sampled_events", sampled_events);
            push_key_u64(output, "skipped_batches", skipped_batches);
            push_key_u64(output, "queue_bytes", queue_bytes);
            push_key_u64(output, "queue_limit", queue_limit);
        }
        AcquisitionTraceEvent::HotPixel {
            status,
            generation,
            candidates,
            mask_words,
            evidence_available,
        } => {
            push_key_token(output, "event", "hot_pixel");
            push_key_token(output, "status", status.name());
            push_key_u64(output, "generation", generation);
            push_key_u64(output, "candidates", candidates as u64);
            push_key_u64(output, "mask_words", mask_words);
            push_key_u64(output, "evidence_available", u64::from(evidence_available));
        }
        AcquisitionTraceEvent::Bounds {
            channel,
            bytes,
            byte_limit,
            count,
            count_limit,
        } => {
            push_key_token(output, "event", "bounds");
            push_key_token(output, "channel", channel.name());
            push_key_u64(output, "bytes", bytes);
            push_key_u64(output, "byte_limit", byte_limit);
            push_key_u64(output, "count", count);
            push_key_u64(output, "count_limit", count_limit);
        }
        AcquisitionTraceEvent::Fault { fault, recovered } => {
            push_key_token(output, "event", "fault");
            push_key_token(output, "fault", fault.name());
            push_key_u64(output, "recovered", u64::from(recovered));
        }
        AcquisitionTraceEvent::Finalize {
            raw_complete,
            derived_complete,
            queue_empty,
            admitted_events,
            admitted_triggers,
            admitted_piezo,
            derived_events,
            derived_triggers,
            derived_piezo,
            raw_blocks_admitted,
            raw_blocks_written,
        } => {
            push_key_token(output, "event", "finalize");
            push_key_u64(output, "raw_complete", u64::from(raw_complete));
            push_key_u64(output, "derived_complete", u64::from(derived_complete));
            push_key_u64(output, "queue_empty", u64::from(queue_empty));
            push_key_u64(output, "admitted_events", admitted_events);
            push_key_u64(output, "admitted_triggers", admitted_triggers);
            push_key_u64(output, "admitted_piezo", admitted_piezo);
            push_key_u64(output, "derived_events", derived_events);
            push_key_u64(output, "derived_triggers", derived_triggers);
            push_key_u64(output, "derived_piezo", derived_piezo);
            push_key_u64(output, "raw_blocks_admitted", raw_blocks_admitted);
            push_key_u64(output, "raw_blocks_written", raw_blocks_written);
        }
        AcquisitionTraceEvent::Shutdown {
            preview_closed,
            rerun_closed,
            queue_empty,
            failed_channels,
            total_channels,
        } => {
            push_key_token(output, "event", "shutdown");
            push_key_u64(output, "preview_closed", u64::from(preview_closed));
            push_key_u64(output, "rerun_closed", u64::from(rerun_closed));
            push_key_u64(output, "queue_empty", u64::from(queue_empty));
            push_key_u64(output, "failed_channels", failed_channels);
            push_key_u64(output, "total_channels", total_channels);
        }
    }
}

fn encode_supervisor_event(output: &mut Vec<u8>, event: SupervisorTraceEvent) {
    match event {
        SupervisorTraceEvent::Spec { seed, fault } => {
            push_key_token(output, "event", "spec");
            push_key_u64(output, "seed", seed);
            push_key_token(output, "fault", fault.name());
        }
        SupervisorTraceEvent::Outcome {
            outcome,
            steps,
            virtual_time_ns,
        } => {
            push_key_token(output, "event", "outcome");
            push_key_token(output, "outcome", outcome.name());
            push_key_u64(output, "steps", steps as u64);
            push_key_u64(output, "virtual_time_ns", virtual_time_ns);
        }
        SupervisorTraceEvent::Commands {
            count,
            delivered,
            failed,
        } => {
            push_key_token(output, "event", "commands");
            push_key_u64(output, "count", count);
            push_key_u64(output, "delivered", delivered);
            push_key_u64(output, "failed", failed);
        }
        SupervisorTraceEvent::Cleanup {
            stages,
            effects,
            escalations,
            poisoned,
        } => {
            push_key_token(output, "event", "cleanup");
            push_key_u64(output, "stages", stages);
            push_key_u64(output, "effects", effects);
            push_key_u64(output, "escalations", escalations as u64);
            push_key_u64(output, "poisoned", u64::from(poisoned));
        }
        SupervisorTraceEvent::Process { reaped } => {
            push_key_token(output, "event", "process");
            push_key_u64(output, "reaped", reaped);
        }
        SupervisorTraceEvent::Protocol {
            failures,
            stale_rejections,
            duplicate_rejections,
            session_errors,
        } => {
            push_key_token(output, "event", "protocol");
            push_key_u64(output, "failures", failures);
            push_key_u64(output, "stale_rejections", stale_rejections);
            push_key_u64(output, "duplicate_rejections", duplicate_rejections);
            push_key_u64(output, "session_errors", session_errors);
        }
        SupervisorTraceEvent::Wakes {
            signals,
            takes,
            notifications,
        } => {
            push_key_token(output, "event", "wakes");
            push_key_u64(output, "signals", signals);
            push_key_u64(output, "takes", takes);
            push_key_u64(output, "notifications", notifications);
        }
        SupervisorTraceEvent::Output {
            stdout_peak_bytes,
            stdout_rejected_bytes,
            stderr_bytes,
            stderr_dropped,
        } => {
            push_key_token(output, "event", "output");
            push_key_u64(output, "stdout_peak_bytes", stdout_peak_bytes);
            push_key_u64(output, "stdout_rejected_bytes", stdout_rejected_bytes);
            push_key_u64(output, "stderr_bytes", stderr_bytes);
            push_key_u64(output, "stderr_dropped", stderr_dropped);
        }
        SupervisorTraceEvent::SlowConsumer { latched } => {
            push_key_token(output, "event", "slow_consumer");
            push_key_u64(output, "latched", u64::from(latched));
        }
        SupervisorTraceEvent::SessionErrors { count } => {
            push_key_token(output, "event", "session_errors");
            push_key_u64(output, "count", count);
        }
        SupervisorTraceEvent::Verified { verified } => {
            push_key_token(output, "event", "verified");
            push_key_u64(output, "verified", u64::from(verified));
        }
    }
}

fn encode_storage_event(output: &mut Vec<u8>, event: StorageTraceEvent) {
    match event {
        StorageTraceEvent::Phase {
            phase,
            outcome,
            bytes,
            entries,
        } => {
            push_key_token(output, "event", "phase");
            push_key_token(output, "phase", phase.name());
            push_key_token(output, "outcome", outcome.name());
            push_key_u64(output, "bytes", bytes);
            push_key_u64(output, "entries", entries);
        }
        StorageTraceEvent::Crash {
            discarded_handles,
            discarded_files,
            discarded_bytes,
            truncated_files,
            lost_volatile_bytes,
            durable_artifacts,
            verified,
        } => {
            push_key_token(output, "event", "crash");
            push_key_u64(output, "discarded_handles", discarded_handles);
            push_key_u64(output, "discarded_files", discarded_files);
            push_key_u64(output, "discarded_bytes", discarded_bytes);
            push_key_u64(output, "truncated_files", truncated_files);
            push_key_u64(output, "lost_volatile_bytes", lost_volatile_bytes);
            push_key_u64(output, "durable_artifacts", durable_artifacts);
            push_key_u64(output, "verified", u64::from(verified));
        }
        StorageTraceEvent::Fault {
            fault,
            injected,
            recovered,
            durable_after,
        } => {
            push_key_token(output, "event", "fault");
            push_key_token(output, "fault", fault.name());
            push_key_u64(output, "injected", u64::from(injected));
            push_key_u64(output, "recovered", u64::from(recovered));
            push_key_u64(output, "durable_after", u64::from(durable_after));
        }
        StorageTraceEvent::Accounting {
            total_file_bytes,
            durable_file_bytes,
            peak_file_bytes,
            capacity_bytes,
            open_handles,
            handle_limit,
            nodes,
            node_limit,
            history_dropped,
        } => {
            push_key_token(output, "event", "accounting");
            push_key_u64(output, "total_file_bytes", total_file_bytes);
            push_key_u64(output, "durable_file_bytes", durable_file_bytes);
            push_key_u64(output, "peak_file_bytes", peak_file_bytes);
            push_key_u64(output, "capacity_bytes", capacity_bytes);
            push_key_u64(output, "open_handles", open_handles);
            push_key_u64(output, "handle_limit", handle_limit);
            push_key_u64(output, "nodes", nodes);
            push_key_u64(output, "node_limit", node_limit);
            push_key_u64(output, "history_dropped", history_dropped);
        }
        StorageTraceEvent::Finalize {
            artifacts,
            faults_recovered,
            verified,
        } => {
            push_key_token(output, "event", "finalize");
            push_key_u64(output, "artifacts", artifacts);
            push_key_u64(output, "faults_recovered", faults_recovered);
            push_key_u64(output, "verified", u64::from(verified));
        }
    }
}

fn encode_event(event: TraceEventKind, output: &mut Vec<u8>) {
    match event {
        TraceEventKind::WakeScheduled {
            wake_id,
            actor,
            deadline,
            reason,
        } => {
            output.extend_from_slice(b"wake_scheduled");
            push_key_u64(output, "id", wake_id.raw());
            push_key_u64(output, "actor", actor.raw() as u64);
            push_key_u64(output, "deadline_ns", deadline.nanoseconds());
            push_key_token(output, "reason", reason.name());
        }
        TraceEventKind::WakeCanceled {
            wake_id,
            actor,
            deadline,
            reason,
        } => {
            output.extend_from_slice(b"wake_canceled");
            push_key_u64(output, "id", wake_id.raw());
            push_key_u64(output, "actor", actor.raw() as u64);
            push_key_u64(output, "deadline_ns", deadline.nanoseconds());
            push_key_token(output, "reason", reason.name());
        }
        TraceEventKind::WakeFired {
            wake_id,
            actor,
            deadline,
            reason,
        } => {
            output.extend_from_slice(b"wake_fired");
            push_key_u64(output, "id", wake_id.raw());
            push_key_u64(output, "actor", actor.raw() as u64);
            push_key_u64(output, "deadline_ns", deadline.nanoseconds());
            push_key_token(output, "reason", reason.name());
        }
        TraceEventKind::FaultInjected { index, fault } => {
            encode_fault(output, fault);
            push_key_u64(output, "index", index as u64);
        }
        TraceEventKind::MessageSent {
            message_id,
            from,
            to,
            sequence,
            generation,
            payload_bytes,
        } => {
            output.extend_from_slice(b"message_sent");
            push_key_u64(output, "id", message_id.raw());
            push_key_u64(output, "from", from.raw() as u64);
            push_key_u64(output, "to", to.raw() as u64);
            push_key_u64(output, "sequence", sequence);
            push_key_u64(output, "generation", generation);
            push_key_u64(output, "bytes", payload_bytes);
        }
        TraceEventKind::MessageDelivered {
            message_id,
            from,
            to,
            sequence,
            generation,
            payload_bytes,
        } => {
            output.extend_from_slice(b"message_delivered");
            push_key_u64(output, "id", message_id.raw());
            push_key_u64(output, "from", from.raw() as u64);
            push_key_u64(output, "to", to.raw() as u64);
            push_key_u64(output, "sequence", sequence);
            push_key_u64(output, "generation", generation);
            push_key_u64(output, "bytes", payload_bytes);
        }
        TraceEventKind::MessageDropped {
            message_id,
            from,
            to,
            sequence,
            payload_bytes,
        } => {
            output.extend_from_slice(b"message_dropped");
            push_key_u64(output, "id", message_id.raw());
            push_key_u64(output, "from", from.raw() as u64);
            push_key_u64(output, "to", to.raw() as u64);
            push_key_u64(output, "sequence", sequence);
            push_key_u64(output, "bytes", payload_bytes);
        }
        TraceEventKind::MessageDuplicated {
            original_id,
            duplicate_id,
            from,
            to,
            sequence,
            payload_bytes,
        } => {
            output.extend_from_slice(b"message_duplicated");
            push_key_u64(output, "original_id", original_id.raw());
            push_key_u64(output, "duplicate_id", duplicate_id.raw());
            push_key_u64(output, "from", from.raw() as u64);
            push_key_u64(output, "to", to.raw() as u64);
            push_key_u64(output, "sequence", sequence);
            push_key_u64(output, "bytes", payload_bytes);
        }
        TraceEventKind::MessageCorrupted {
            message_id,
            original_sequence,
            corrupted_sequence,
        } => {
            output.extend_from_slice(b"message_corrupted");
            push_key_u64(output, "id", message_id.raw());
            push_key_u64(output, "original_sequence", original_sequence);
            push_key_u64(output, "corrupted_sequence", corrupted_sequence);
        }
        TraceEventKind::RequestIssued {
            actor,
            sequence,
            payload_bytes,
        } => {
            output.extend_from_slice(b"request_issued");
            push_key_u64(output, "actor", actor.raw() as u64);
            push_key_u64(output, "sequence", sequence);
            push_key_u64(output, "bytes", payload_bytes);
        }
        TraceEventKind::RequestRetried {
            actor,
            sequence,
            attempt,
        } => {
            output.extend_from_slice(b"request_retried");
            push_key_u64(output, "actor", actor.raw() as u64);
            push_key_u64(output, "sequence", sequence);
            push_key_u64(output, "attempt", attempt as u64);
        }
        TraceEventKind::RequestAccepted {
            actor,
            sequence,
            payload_bytes,
        } => {
            output.extend_from_slice(b"request_accepted");
            push_key_u64(output, "actor", actor.raw() as u64);
            push_key_u64(output, "sequence", sequence);
            push_key_u64(output, "bytes", payload_bytes);
        }
        TraceEventKind::RequestRejected {
            actor,
            sequence,
            rejection,
        } => {
            output.extend_from_slice(b"request_rejected");
            push_key_u64(output, "actor", actor.raw() as u64);
            push_key_u64(output, "sequence", sequence);
            push_key_token(output, "reason", rejection.name());
        }
        TraceEventKind::ResponseAccepted {
            actor,
            sequence,
            payload_bytes,
        } => {
            output.extend_from_slice(b"response_accepted");
            push_key_u64(output, "actor", actor.raw() as u64);
            push_key_u64(output, "sequence", sequence);
            push_key_u64(output, "bytes", payload_bytes);
        }
        TraceEventKind::ResponseRejected {
            actor,
            sequence,
            rejection,
        } => {
            output.extend_from_slice(b"response_rejected");
            push_key_u64(output, "actor", actor.raw() as u64);
            push_key_u64(output, "sequence", sequence);
            push_key_token(output, "reason", rejection.name());
        }
        TraceEventKind::OracleFailed { oracle, violation } => {
            output.extend_from_slice(b"oracle_failed");
            push_key_token(output, "oracle", oracle.name());
            let code = violation.canonical_kind();
            push_key_token(output, "violation", code);
        }
        TraceEventKind::Replay { actor, event } => {
            output.extend_from_slice(b"replay");
            push_key_u64(output, "actor", actor.raw() as u64);
            encode_replay_event(output, event);
        }
        TraceEventKind::Service { actor, event } => {
            output.extend_from_slice(b"service");
            push_key_u64(output, "actor", actor.raw() as u64);
            encode_service_event(output, event);
        }
        TraceEventKind::Acquisition { actor, event } => {
            output.extend_from_slice(b"acquisition");
            push_key_u64(output, "actor", actor.raw() as u64);
            encode_acquisition_event(output, event);
        }
        TraceEventKind::Supervisor { actor, event } => {
            output.extend_from_slice(b"supervisor");
            push_key_u64(output, "actor", actor.raw() as u64);
            encode_supervisor_event(output, event);
        }
        TraceEventKind::Storage { actor, event } => {
            output.extend_from_slice(b"storage");
            push_key_u64(output, "actor", actor.raw() as u64);
            encode_storage_event(output, event);
        }
    }
}

fn encode_record_line(record: &TraceRecord, output: &mut Vec<u8>) {
    output.extend_from_slice(b"r ");
    push_u64(output, record.sequence);
    output.push(b' ');
    push_u64(output, record.time.nanoseconds());
    output.push(b' ');
    encode_event(record.event, output);
    output.push(b'\n');
}

fn encode_footer(footer: &TraceFooter, stats: &TraceStats, output: &mut Vec<u8>) {
    output.extend_from_slice(b"end");
    push_key_u64(output, "records_total", stats.total_records);
    push_key_u64(output, "records_stored", stats.stored_records);
    push_key_u64(output, "dropped_records", stats.dropped_records);
    push_key_u64(output, "dropped_bytes", stats.dropped_bytes);
    push_key_u64(output, "steps", footer.steps);
    push_key_u64(output, "time_ns", footer.final_time.nanoseconds());
    push_key_token(output, "status", footer.status.name());
    output.push(b'\n');
}

fn maximum_footer_bytes() -> usize {
    let footer = TraceFooter {
        steps: u64::MAX,
        final_time: SimTime::MAX,
        status: TraceStatus::Failed,
    };
    let stats = TraceStats {
        total_records: u64::MAX,
        stored_records: u64::MAX,
        dropped_records: u64::MAX,
        stored_bytes: u64::MAX,
        dropped_bytes: u64::MAX,
    };
    let mut bytes = Vec::new();
    encode_footer(&footer, &stats, &mut bytes);
    bytes.len()
}

#[derive(Debug)]
pub struct TraceBuffer {
    metadata: TraceMetadata,
    limits: TraceLimits,
    records: Vec<TraceRecord>,
    total_records: u64,
    stored_bytes: u64,
    dropped_records: u64,
    dropped_bytes: u64,
    record_budget: u64,
    scratch: Vec<u8>,
}

impl TraceBuffer {
    pub fn new(metadata: TraceMetadata, limits: TraceLimits) -> Result<Self, TraceError> {
        if limits.max_records == 0 || limits.max_records > MAX_TRACE_RECORDS {
            return Err(TraceError::InvalidRecordLimit {
                value: limits.max_records,
                maximum: MAX_TRACE_RECORDS,
            });
        }
        if limits.max_bytes == 0 || limits.max_bytes > MAX_TRACE_BYTES {
            return Err(TraceError::InvalidByteLimit {
                value: limits.max_bytes,
                maximum: MAX_TRACE_BYTES,
            });
        }
        let mut header = Vec::new();
        encode_header(&metadata, &mut header);
        let header_bytes = header.len() as u64;
        let footer_bytes = maximum_footer_bytes() as u64;
        let minimum = header_bytes.saturating_add(footer_bytes);
        if limits.max_bytes < minimum {
            return Err(TraceError::ByteBudgetTooSmall {
                minimum,
                actual: limits.max_bytes,
            });
        }
        let record_budget = limits.max_bytes - minimum;
        Ok(Self {
            metadata,
            limits,
            records: Vec::with_capacity(limits.max_records as usize),
            total_records: 0,
            stored_bytes: 0,
            dropped_records: 0,
            dropped_bytes: 0,
            record_budget,
            scratch: Vec::new(),
        })
    }

    pub fn metadata(&self) -> &TraceMetadata {
        &self.metadata
    }

    pub fn append(&mut self, time: SimTime, event: TraceEventKind) -> TraceRecord {
        let sequence = self.total_records.saturating_add(1);
        self.total_records = sequence;
        let record = TraceRecord {
            sequence,
            time,
            event,
        };
        self.scratch.clear();
        encode_record_line(&record, &mut self.scratch);
        let line_bytes = self.scratch.len() as u64;
        if self.records.len() < self.limits.max_records as usize
            && self.stored_bytes.saturating_add(line_bytes) <= self.record_budget
        {
            self.records.push(record);
            self.stored_bytes = self.stored_bytes.saturating_add(line_bytes);
        } else {
            self.dropped_records = self.dropped_records.saturating_add(1);
            self.dropped_bytes = self.dropped_bytes.saturating_add(line_bytes);
        }
        record
    }

    pub fn stats(&self) -> TraceStats {
        TraceStats {
            total_records: self.total_records,
            stored_records: self.records.len() as u64,
            dropped_records: self.dropped_records,
            stored_bytes: self.stored_bytes,
            dropped_bytes: self.dropped_bytes,
        }
    }

    pub fn finalize(self, footer: TraceFooter) -> TraceArtifact {
        let stats = self.stats();
        let mut bytes = Vec::with_capacity(self.limits.max_bytes as usize);
        encode_header(&self.metadata, &mut bytes);
        for record in &self.records {
            encode_record_line(record, &mut bytes);
        }
        encode_footer(&footer, &stats, &mut bytes);
        let hash = TraceHash::from_bytes(sha256(&bytes));
        TraceArtifact { bytes, hash, stats }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BuildRevision, PROTOCOL_SCHEMA_VERSION, TRACE_SCHEMA_VERSION, TraceBuffer, TraceError,
        TraceEventKind, TraceFooter, TraceMetadata, TraceStatus,
    };
    use crate::clock::SimTime;
    use crate::digest::{ConfigHash, TraceHash, sha256};
    use crate::kernel::{ActorId, MessageId};
    use crate::plan::{ScenarioId, TraceLimits};
    use crate::rng::SimSeed;

    fn metadata() -> TraceMetadata {
        TraceMetadata {
            trace_schema_version: TRACE_SCHEMA_VERSION,
            protocol_schema_version: PROTOCOL_SCHEMA_VERSION,
            scenario: ScenarioId::ProtocolPipeline,
            seed: SimSeed::new(42),
            config_hash: ConfigHash::from_bytes(sha256(b"plan")),
            build_revision: BuildRevision::new("test/build-1").unwrap(),
        }
    }

    fn message_event(message_id: u64) -> TraceEventKind {
        TraceEventKind::MessageSent {
            message_id: MessageId::new(message_id),
            from: ActorId::new(1),
            to: ActorId::new(2),
            sequence: message_id,
            generation: 1,
            payload_bytes: 16,
        }
    }

    #[test]
    fn canonical_serialization_matches_pinned_bytes_and_hash() {
        let metadata = metadata();
        let mut buffer = TraceBuffer::new(
            metadata.clone(),
            TraceLimits {
                max_records: 8,
                max_bytes: 4096,
            },
        )
        .unwrap();
        let event = TraceEventKind::WakeScheduled {
            wake_id: {
                let mut kernel = crate::kernel::SimKernel::<u8>::new(
                    crate::clock::SimClock::new(SimTime::ZERO),
                    1,
                )
                .unwrap();
                kernel
                    .schedule(
                        ActorId::new(3),
                        crate::clock::WakeAt::new(SimTime::from_nanoseconds(120)),
                        0,
                    )
                    .unwrap()
            },
            actor: ActorId::new(3),
            deadline: SimTime::from_nanoseconds(120),
            reason: crate::kernel::WakeReason::ClientSend,
        };
        let record = buffer.append(SimTime::from_nanoseconds(10), event);
        assert_eq!(record.sequence, 1);
        let artifact = buffer.finalize(TraceFooter {
            steps: 1,
            final_time: SimTime::from_nanoseconds(120),
            status: TraceStatus::Passed,
        });
        let config_hex = metadata.config_hash.to_hex();
        let expected = format!(
            "capture-sim-trace 1\nmeta trace_schema=1 protocol_schema=1 scenario=protocol_pipeline seed=42 config_sha256={config_hex} build=test/build-1\nr 1 10 wake_scheduled id=1 actor=3 deadline_ns=120 reason=client_send\nend records_total=1 records_stored=1 dropped_records=0 dropped_bytes=0 steps=1 time_ns=120 status=passed\n"
        );
        assert_eq!(String::from_utf8(artifact.bytes.clone()).unwrap(), expected);
        assert_eq!(
            artifact.hash,
            TraceHash::from_bytes(sha256(artifact.bytes.as_slice()))
        );
        let mut second = TraceBuffer::new(
            metadata,
            TraceLimits {
                max_records: 8,
                max_bytes: 4096,
            },
        )
        .unwrap();
        second.append(SimTime::from_nanoseconds(10), event);
        let second_artifact = second.finalize(TraceFooter {
            steps: 1,
            final_time: SimTime::from_nanoseconds(120),
            status: TraceStatus::Passed,
        });
        assert_eq!(artifact.bytes, second_artifact.bytes);
        assert_eq!(artifact.hash, second_artifact.hash);
    }

    #[test]
    fn record_limit_truncates_with_accounting() {
        let metadata = metadata();
        let limits = TraceLimits {
            max_records: 2,
            max_bytes: 4096,
        };
        let mut first = TraceBuffer::new(metadata.clone(), limits).unwrap();
        let mut second = TraceBuffer::new(metadata, limits).unwrap();
        for index in 1..=5 {
            first.append(SimTime::from_nanoseconds(index), message_event(index));
            second.append(SimTime::from_nanoseconds(index), message_event(index));
        }
        let stats = first.stats();
        assert_eq!(stats.total_records, 5);
        assert_eq!(stats.stored_records, 2);
        assert_eq!(stats.dropped_records, 3);
        assert!(stats.stored_bytes > 0);
        assert!(stats.dropped_bytes > 0);
        let first_artifact = first.finalize(TraceFooter {
            steps: 5,
            final_time: SimTime::from_nanoseconds(5),
            status: TraceStatus::Passed,
        });
        let second_artifact = second.finalize(TraceFooter {
            steps: 5,
            final_time: SimTime::from_nanoseconds(5),
            status: TraceStatus::Passed,
        });
        assert_eq!(first_artifact.bytes, second_artifact.bytes);
        assert_eq!(first_artifact.hash, second_artifact.hash);
        let text = String::from_utf8(first_artifact.bytes).unwrap();
        assert!(text.contains("dropped_records=3"));
        assert!(text.contains("records_stored=2"));
        assert!(!text.contains("sequence=5"));
    }

    #[test]
    fn byte_limit_bounds_serialized_trace() {
        let metadata = metadata();
        let limits = TraceLimits {
            max_records: 1000,
            max_bytes: 1024,
        };
        let mut buffer = TraceBuffer::new(metadata, limits).unwrap();
        for index in 1..=100 {
            buffer.append(SimTime::from_nanoseconds(index), message_event(index));
        }
        let stats = buffer.stats();
        assert!(stats.dropped_records > 0);
        assert!(stats.stored_records < 100);
        assert_eq!(stats.total_records, 100);
        assert_eq!(
            stats.stored_records + stats.dropped_records,
            stats.total_records
        );
        let artifact = buffer.finalize(TraceFooter {
            steps: 100,
            final_time: SimTime::from_nanoseconds(100),
            status: TraceStatus::Failed,
        });
        assert!(artifact.bytes.len() <= 1024);
        assert!(stats.stored_bytes <= 1024);
        assert_eq!(
            artifact.hash,
            TraceHash::from_bytes(sha256(artifact.bytes.as_slice()))
        );
    }

    #[test]
    fn invalid_limits_and_build_revision_are_rejected() {
        let metadata = metadata();
        assert!(matches!(
            TraceBuffer::new(
                metadata.clone(),
                TraceLimits {
                    max_records: 0,
                    max_bytes: 4096,
                }
            ),
            Err(TraceError::InvalidRecordLimit { .. })
        ));
        assert!(matches!(
            TraceBuffer::new(
                metadata.clone(),
                TraceLimits {
                    max_records: 8,
                    max_bytes: 64,
                }
            ),
            Err(TraceError::ByteBudgetTooSmall { .. })
        ));
        assert_eq!(
            BuildRevision::new(""),
            Err(TraceError::InvalidBuildRevision)
        );
        assert_eq!(
            BuildRevision::new("invalid revision"),
            Err(TraceError::InvalidBuildRevision)
        );
        assert!(BuildRevision::new("ok/build-1").is_ok());
        let hash = TraceHash::from_bytes([0xab; 32]);
        assert_eq!(TraceHash::from_hex(&hash.to_hex()).unwrap(), hash);
        assert!(matches!(
            TraceHash::from_hex("00"),
            Err(crate::digest::HashError::InvalidLength { .. })
        ));
        assert!(matches!(
            TraceHash::from_hex(&"z".repeat(64)),
            Err(crate::digest::HashError::InvalidDigit { .. })
        ));
    }
}
