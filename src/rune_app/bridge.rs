mod agent;
mod bench;
mod command;
mod discovery;
mod error;
mod event_job;
mod replay;
mod rerun;
mod service_bridge;
mod settings_store;
mod shutdown;
mod supervisor;
mod voice;
mod wake;

pub use agent::{
    AgentAcquisitionSection, AgentAppSection, AgentBenchSection, AgentBridge, AgentCachedCamera,
    AgentCachedDiscovery, AgentCommand, AgentCommandOutcome, AgentConfigurationSection,
    AgentDiscoveryState, AgentHotPixelSection, AgentPaintEvidence, AgentPendingRequest,
    AgentPiezoSection, AgentPreviewSection, AgentReadTool, AgentRecentDiagnostics,
    AgentRecordingSection, AgentReplaySection, AgentRequestKind, AgentSessionError, AgentSnapshot,
    AgentSnapshotEnvelope, AgentUsbSpeed, AgentVisualizationSection, AgentWireMessage,
    MAX_AGENT_MESSAGE_BYTES, paint_digest,
};
pub use discovery::{
    AutoConnectFailureClass, CameraCandidate, CameraDiscovery, CameraDiscoveryCore,
    CameraDiscoverySnapshot, CameraDiscoveryStatus, CameraProbe, CameraProbeError, CameraSelector,
    CameraUsbSpeed, DiscoveryAmbiguity, DiscoveryError,
};
pub use error::{AgentBridgeError, BridgeError, SupervisorError};
pub use event_job::{
    EventJobError, JobOutputUpdate, NativeEventJobKind, NativeEventJobManager,
    NativeEventJobSnapshot, NativeEventJobStage, NativeEventJobStatus, event_job_arguments,
    parse_job_output_line, progress_percent,
};
pub use replay::{
    ReplayAnalysisError, ReplayAnalysisManager, ReplayAnalysisOperation, ReplayClipExportMode,
    ReplayClipProgress, ReplayEventRecord, ReplayOutcome, ReplayProgressRecord, ReplayRequestId,
    ReplayResultRecord, ReplaySupervisorEvent, ReplaySupervisorEventKind,
};
pub use rerun::{
    LinkStatus, RerunCursor, RerunLinkCore, RerunLinkError, RerunLinkLifecycle, RerunLinkTarget,
    RerunPlaybackLink,
};
pub use service_bridge::{
    BRIDGE_RECORDING_PREPARATION_TIMEOUT_SECONDS, BridgePreparationStage,
    BridgeRecordingPreparation, COMMAND_CONFIRM_TIMEOUT_SECONDS, DEFAULT_PREVIEW_FPS,
    ReplayPlaybackOptions, ServiceBridge, SourceLaunchRequest,
};
pub use settings_store::{
    FileSettingsStorage, SettingsCompletion, SettingsPersistence, default_settings_path,
};
pub use shutdown::{
    SHUTDOWN_CLEANUP_TIMEOUT_SECONDS, ShutdownAction, ShutdownCoordinator, ShutdownIntent,
    ShutdownOutcome, ShutdownPhaseView, ShutdownRejection, ShutdownSnapshot,
};
pub use supervisor::{
    CompletionReason, MAX_REPLAY_LVDT_BATCHES, MAX_REPLAY_LVDT_QUEUED_SAMPLES, PreviewFrameHandle,
    ReplayFrontendEvent, SessionErrorRecord, SupervisorController, SupervisorLaunch,
    SupervisorMessage, SupervisorPhase, SupervisorSnapshot, capture_worker_arguments,
    default_worker_program, replay_worker_arguments,
};
pub use voice::{
    MAX_VOICE_TRANSCRIPTS, VoiceError, VoiceLifecycle, VoiceListener, VoiceListenerCore,
    VoiceListenerPhase, VoiceListenerSnapshot, VoiceListenerStatus,
};
pub use wake::WakeNotify;
