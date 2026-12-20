use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use app_service_core::{
    AppService, CommandRequest, CommandSequence, CommandSource, HardwareDomain,
    HardwareObservation, HardwarePresence, ReconcilePlan, RecordingDestination, ServiceCommand,
    ServiceEffect, ServiceInput, ServiceRejection, ServiceResult, ServiceSource, ServiceStateView,
    SessionGeneration, Settings, SettingsCommand, SettingsStorage,
};
use capture_protocol_core::wire;
use capture_protocol_core::{CommandKind, Diagnostics, Source};
use native_instruments::{
    BenchInstrumentTargets, BenchInstrumentsUpdate, BenchPreset, InstrumentDisplayState,
    ScopeChannel,
};
use rune::{Key, KeyEvent, Tx};

use super::agent::{
    AgentBridge, AgentCachedDiscovery, AgentCommand, AgentCommandOutcome, AgentPaintEvidence,
    AgentPendingRequest, AgentRequestKind, AgentSnapshotEnvelope, AgentWireMessage,
    failure_payload, serialize_wire,
};
use super::bench::{BenchConfig, BenchController};
use super::command::{encode_service_command, encode_simple_command, resolve_recording_path};
use super::discovery::{
    AutoConnectFailureClass, CameraCandidate, CameraDiscovery, CameraDiscoverySnapshot,
    CameraDiscoveryStatus, CameraSelector,
};
use super::error::{BridgeError, SupervisorError};
use super::event_job::{
    NativeEventJobKind, NativeEventJobManager, NativeEventJobSnapshot, NativeEventJobStatus,
};
use super::replay::{
    ReplayAnalysisManager, ReplayAnalysisOperation, ReplayEventRecord, ReplayProgressRecord,
    ReplayRequestId, ReplayResultRecord,
};
use super::rerun::{LinkStatus, RerunLinkTarget, RerunPlaybackLink};
use super::settings_store::{FileSettingsStorage, SettingsCompletion, SettingsPersistence};
use super::shutdown::{
    ShutdownAction, ShutdownCoordinator, ShutdownIntent, ShutdownOutcome, ShutdownSnapshot,
};
use super::supervisor::{
    CompletionReason, ReplayFrontendEvent, SupervisorController, SupervisorLaunch, SupervisorPhase,
    SupervisorSnapshot, capture_worker_arguments, default_worker_program, replay_worker_arguments,
};
use super::voice::{VoiceListener, VoiceListenerSnapshot};
use super::wake::WakeNotify;

pub const DEFAULT_PREVIEW_FPS: u16 = 120;
pub const COMMAND_CONFIRM_TIMEOUT_SECONDS: f64 = 5.0;
const MAX_PENDING_COMMANDS: usize = 16;
pub const BRIDGE_RECORDING_PREPARATION_TIMEOUT_SECONDS: f64 = 15.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BridgePreparationStage {
    CalibratingHotPixels,
    DarkeningDisplays,
    ArmingBench,
}

impl BridgePreparationStage {
    pub fn label(self) -> &'static str {
        match self {
            Self::CalibratingHotPixels => "Calibrating hot pixels",
            Self::DarkeningDisplays => "Darkening displays",
            Self::ArmingBench => "Arming bench",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BridgeRecordingPreparation {
    Idle,
    Active {
        stage: BridgePreparationStage,
        destination: PathBuf,
        preset_summary: String,
    },
    Failed {
        stage: BridgePreparationStage,
        message: String,
    },
    Cancelled {
        stage: BridgePreparationStage,
        message: String,
    },
}

impl Default for BridgeRecordingPreparation {
    fn default() -> Self {
        Self::Idle
    }
}

struct ActiveBenchPreparation {
    stage: BridgePreparationStage,
    destination: Option<String>,
    targets: BenchInstrumentTargets,
    preset: BenchPreset,
    display_generation_required: Option<u64>,
    arm_generation: Option<u64>,
    arm_started: bool,
    darken_started: bool,
    deadline: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayPlaybackOptions {
    pub start_us: Option<u64>,
    pub end_us_exclusive: Option<u128>,
    pub looping: bool,
}

impl Default for ReplayPlaybackOptions {
    fn default() -> Self {
        Self {
            start_us: None,
            end_us_exclusive: None,
            looping: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceLaunchRequest {
    Camera,
    Synthetic,
    Replay {
        path: PathBuf,
        playback: ReplayPlaybackOptions,
    },
}

impl SourceLaunchRequest {
    pub fn source(&self) -> Source {
        match self {
            Self::Camera => Source::Camera,
            Self::Synthetic => Source::Synthetic,
            Self::Replay { .. } => Source::Replay,
        }
    }
}

struct PendingCommand {
    generation: SessionGeneration,
    sequence: CommandSequence,
    command: ServiceCommand,
    baseline_sequence: Option<u64>,
    deadline: Option<f64>,
}

enum PendingResolution {
    Wait,
    Confirm,
    Reject(String),
}

pub struct ServiceBridge {
    wake: Arc<WakeNotify>,
    bench: BenchController,
    bench_requested_config: BenchConfig,
    bench_config_initialized: bool,
    bench_config_pending: bool,
    bench_preparation_active: Option<ActiveBenchPreparation>,
    bench_preparation_view: BridgeRecordingPreparation,
    bench_darkened_for_recording: bool,
    last_recording_active: bool,
    service: AppService,
    supervisor: SupervisorController,
    replay: ReplayAnalysisManager,
    discovery: CameraDiscovery,
    event_jobs: NativeEventJobManager,
    rerun: RerunPlaybackLink,
    agent: AgentBridge,
    voice: VoiceListener,
    shutdown: ShutdownCoordinator,
    settings_io: SettingsPersistence,
    pending_commands: VecDeque<PendingCommand>,
    recording_context: capture_protocol_core::recording_context::RecordingContext,
    last_session_generation: u64,
    last_discovery_revision: u64,
    last_event_job_revision: u64,
    last_rerun_revision: u64,
    last_voice_revision: u64,
    last_replay_events_dropped: u64,
    last_paint_sequence: Option<u64>,
    last_paint: Option<AgentPaintEvidence>,
    last_agent_publication_revision: Option<u64>,
    agent_discovery: Option<AgentCachedDiscovery>,
    hardware_observation: HardwareObservation,
    last_service_state: ServiceStateView,
    last_hardware_generation: u64,
    last_voice_commands_enabled: bool,
    last_settings_load_generation: Option<u64>,
    last_settings_save_generation: Option<u64>,
    stale_settings_completions: u64,
    internal_rejections: u64,
    pending_command_overflow: u64,
    visible_revision: u64,
    last_polled_visible_revision: u64,
    status_line: String,
    settings_status: String,
    admission_closed: bool,
    shutdown_finalized: bool,
    clock: f64,
}

impl Default for ServiceBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl ServiceBridge {
    pub fn new() -> Self {
        Self::with_storage(Arc::new(FileSettingsStorage::default_path()))
    }

    pub fn with_storage(storage: Arc<dyn SettingsStorage + Send + Sync>) -> Self {
        Self::with_settings(storage, Settings::default())
    }

    pub fn with_settings(
        storage: Arc<dyn SettingsStorage + Send + Sync>,
        settings: Settings,
    ) -> Self {
        let wake = Arc::new(WakeNotify::new());
        let bench = BenchController::new(Arc::clone(&wake));
        let service = AppService::new(settings.clone());
        let last_service_state = service.state_view();
        Self {
            bench,
            bench_requested_config: BenchConfig {
                targets: BenchInstrumentTargets::None,
                preset: BenchPreset::default(),
            },
            bench_config_initialized: false,
            bench_config_pending: false,
            bench_preparation_active: None,
            bench_preparation_view: BridgeRecordingPreparation::Idle,
            bench_darkened_for_recording: false,
            last_recording_active: false,
            supervisor: SupervisorController::new(Arc::clone(&wake)),
            replay: ReplayAnalysisManager::new(),
            discovery: CameraDiscovery::new(Arc::clone(&wake)),
            event_jobs: NativeEventJobManager::default_paths(Arc::clone(&wake)),
            rerun: RerunPlaybackLink::new(Arc::clone(&wake)),
            agent: AgentBridge::new(Arc::clone(&wake)),
            voice: VoiceListener::new(Arc::clone(&wake)),
            shutdown: ShutdownCoordinator::new(),
            settings_io: SettingsPersistence::new(storage, Arc::clone(&wake)),
            recording_context: capture_protocol_core::recording_context::RecordingContext::default(
            ),
            wake,
            service,
            pending_commands: VecDeque::with_capacity(MAX_PENDING_COMMANDS),
            last_session_generation: 0,
            last_discovery_revision: 0,
            last_event_job_revision: 0,
            last_rerun_revision: 0,
            last_voice_revision: 0,
            last_replay_events_dropped: 0,
            last_paint_sequence: None,
            last_paint: None,
            last_agent_publication_revision: None,
            agent_discovery: None,
            hardware_observation: HardwareObservation::default(),
            last_service_state,
            last_hardware_generation: 0,
            last_voice_commands_enabled: settings.voice_commands,
            last_settings_load_generation: None,
            last_settings_save_generation: None,
            stale_settings_completions: 0,
            internal_rejections: 0,
            pending_command_overflow: 0,
            visible_revision: 0,
            last_polled_visible_revision: 0,
            status_line: "Idle".to_owned(),
            settings_status: String::new(),
            admission_closed: false,
            shutdown_finalized: false,
            clock: 0.0,
        }
    }

    pub fn setup(&mut self, waker: rune::Waker) {
        self.wake.install(waker);
    }

    pub fn refresh_visible_after_input(&mut self) {
        self.mark_visible();
    }

    fn mark_visible(&mut self) {
        self.visible_revision = self.visible_revision.wrapping_add(1).max(1);
    }

    pub fn visible_revision(&self) -> u64 {
        self.visible_revision
    }

    pub fn status_line(&self) -> &str {
        &self.status_line
    }

    pub fn settings_status(&self) -> &str {
        &self.settings_status
    }

    fn set_status_line(&mut self, line: impl Into<String>) -> bool {
        let line = line.into();
        if self.status_line == line {
            return false;
        }
        self.status_line = line;
        self.mark_visible();
        true
    }

    fn set_settings_status(&mut self, status: impl Into<String>) -> bool {
        let status = status.into();
        if self.settings_status == status {
            return false;
        }
        self.settings_status = status;
        self.mark_visible();
        true
    }

    fn ensure_admission(&self) -> Result<(), BridgeError> {
        if self.admission_closed {
            Err(BridgeError::ShuttingDown {
                generation: self.shutdown.snapshot().generation,
            })
        } else {
            Ok(())
        }
    }

    pub fn admission_closed(&self) -> bool {
        self.admission_closed
    }

    pub fn supervisor_snapshot(&self) -> Arc<SupervisorSnapshot> {
        self.supervisor.snapshot()
    }

    pub fn snapshot(&self) -> Arc<SupervisorSnapshot> {
        self.supervisor.snapshot()
    }

    pub fn service_state(&self) -> ServiceStateView {
        self.service.state_view()
    }

    pub fn hardware_plan(&self) -> ReconcilePlan {
        self.service.reconcile_plan().clone()
    }

    pub fn hardware_observation(&self) -> HardwareObservation {
        self.hardware_observation
    }

    pub fn settings(&self) -> &Settings {
        self.service.settings()
    }

    pub fn bench_update(&self) -> &BenchInstrumentsUpdate {
        self.bench.update()
    }

    pub fn bench_revision(&self) -> u64 {
        self.bench.revision()
    }

    pub fn bench_targets(&self) -> BenchInstrumentTargets {
        self.bench
            .desired_config()
            .map_or(BenchInstrumentTargets::None, |config| config.targets)
    }

    pub fn bench_active_preset(&self) -> BenchPreset {
        self.bench
            .desired_config()
            .map_or(self.bench_requested_config.preset, |config| config.preset)
    }

    pub fn bench_applying_targets(&self) -> Option<BenchInstrumentTargets> {
        self.bench.applying_targets()
    }

    pub fn bench_output_on(&self) -> Option<bool> {
        self.bench.output_on()
    }

    pub fn bench_last_error(&self) -> Option<&str> {
        self.bench.last_error()
    }

    pub fn bench_preparation(&self) -> &BridgeRecordingPreparation {
        &self.bench_preparation_view
    }

    pub fn bench_preparation_active(&self) -> bool {
        self.bench_preparation_active.is_some()
    }

    pub fn sync_bench_configuration(
        &mut self,
        targets: BenchInstrumentTargets,
        preset: BenchPreset,
    ) -> bool {
        let next = BenchConfig { targets, preset };
        if self.bench_config_initialized && self.bench_requested_config == next {
            return false;
        }
        self.bench_config_initialized = true;
        self.bench_requested_config = next;
        self.bench_config_pending = true;
        self.try_apply_bench_configuration();
        true
    }

    fn bench_config_busy(&self) -> bool {
        self.bench_preparation_active.is_some() || self.recording_context_locked()
    }

    fn recording_context_locked(&self) -> bool {
        self.service.recording().is_active()
            || self.service.recording().pending_sequence().is_some()
            || matches!(
                self.supervisor
                    .snapshot()
                    .diagnostics
                    .as_ref()
                    .and_then(|diagnostics| diagnostics.recording.phase),
                Some(
                    wire::RecordingPhase::Starting
                        | wire::RecordingPhase::Recording
                        | wire::RecordingPhase::Flushing
                )
            )
    }

    fn try_apply_bench_configuration(&mut self) -> bool {
        if !self.bench_config_pending || self.bench_config_busy() {
            return false;
        }
        self.bench_config_pending = false;
        let config = self.bench_requested_config;
        let darken = self.service.settings().darken_bench_displays;
        if !config.targets.is_empty() || darken {
            self.bench.ensure_started();
        }
        let changed = self.bench.sync_desired(config.targets, config.preset);
        if let Some(error) = self.bench.last_error().map(str::to_owned) {
            self.set_status_line(format!("Bench settings could not be applied: {error}"));
        }
        self.refresh_hardware_observation();
        changed
    }

    pub fn apply_bench_targets(
        &mut self,
        requested: BenchInstrumentTargets,
    ) -> Result<(), BridgeError> {
        self.ensure_admission()?;
        if self.recording_context_locked() || self.bench_preparation_active.is_some() {
            return Err(BridgeError::InvalidInput(
                "Stop recording or cancel preparation before changing bench settings.",
            ));
        }
        let current = self
            .bench
            .desired_config()
            .map_or(BenchInstrumentTargets::None, |config| config.targets);
        let targets = BenchInstrumentTargets::from_sections(
            current.includes_wavegen() || requested.includes_wavegen(),
            current.includes_scope() || requested.includes_scope(),
        );
        let preset = self.bench_requested_config.preset;
        match self.bench.apply_targets(targets, preset) {
            Ok(_) => {
                let summary = bench_preset_summary(targets, &preset);
                self.set_status_line(format!("Bench presets applied with output off: {summary}."));
                self.refresh_hardware_observation();
                self.mark_visible();
                Ok(())
            }
            Err(error) => {
                self.set_status_line(format!("Could not apply bench presets: {error}"));
                Err(BridgeError::BenchInstrument(error))
            }
        }
    }

    pub fn recheck_bench_usb(&mut self) -> Result<(), BridgeError> {
        self.ensure_admission()?;
        if self.recording_context_locked() || self.bench_preparation_active.is_some() {
            return Err(BridgeError::InvalidInput(
                "Stop recording or cancel preparation before rechecking bench USB.",
            ));
        }
        match self.bench.recheck() {
            Ok(_) => {
                self.set_status_line("Bench USB status refreshed.");
                self.refresh_hardware_observation();
                self.mark_visible();
                Ok(())
            }
            Err(error) => {
                self.set_status_line(format!("Bench USB recheck failed: {error}"));
                Err(BridgeError::BenchInstrument(error))
            }
        }
    }

    pub fn measure_bench_lvdt(&mut self, channel: ScopeChannel) -> Result<(), BridgeError> {
        self.ensure_admission()?;
        self.bench
            .measure_lvdt(channel)
            .map_err(BridgeError::BenchInstrument)
    }

    pub fn cancel_bench_preparation(&mut self) -> Result<bool, BridgeError> {
        self.ensure_admission()?;
        let Some(active) = self.bench_preparation_active.take() else {
            return Ok(false);
        };
        let mut message = "Recording preparation cancelled.".to_owned();
        if active.arm_started
            && let Err(error) = self.bench.fence_arm()
        {
            message.push_str(&format!(
                " The wavegen output could not be restaged off: {error}"
            ));
        }
        if active.darken_started
            && let Err(error) = self.bench.restore_displays()
        {
            message.push_str(&format!(" Bench displays could not be restored: {error}"));
        }
        self.bench_preparation_view = BridgeRecordingPreparation::Cancelled {
            stage: active.stage,
            message: message.clone(),
        };
        self.set_status_line(message);
        self.mark_visible();
        Ok(true)
    }

    pub fn notices(&self) -> &app_service_core::NotificationCenter {
        self.service.notices()
    }

    pub fn service_rejections(&self) -> u64 {
        self.internal_rejections
    }

    pub fn pending_command_overflow(&self) -> u64 {
        self.pending_command_overflow
    }

    pub fn stale_settings_completions(&self) -> u64 {
        self.stale_settings_completions
    }

    pub fn preview_paused(&self) -> Option<bool> {
        self.supervisor.snapshot().preview_paused()
    }

    pub fn replay_ready(&self) -> bool {
        self.replay.is_ready()
    }

    pub fn replay_ready_generation(&self) -> Option<u64> {
        self.replay.ready_generation()
    }

    pub fn replay_progress(&self) -> Option<&ReplayProgressRecord> {
        self.replay.last_progress()
    }

    pub fn replay_result(&self) -> Option<&ReplayResultRecord> {
        self.replay.last_result()
    }

    pub fn replay_source_path(&self) -> Option<PathBuf> {
        self.replay.replay_source_path().map(Path::to_path_buf)
    }

    pub fn take_replay_frontend_events(&mut self) -> Vec<ReplayFrontendEvent> {
        self.supervisor.take_replay_frontend_events()
    }

    pub fn take_replay_lvdt_events(&mut self) -> Vec<capture_protocol_core::ReplayLvdtBatch> {
        self.supervisor.take_replay_lvdt_events()
    }

    #[cfg(test)]
    pub(crate) fn test_push_replay_lvdt_batch(
        &mut self,
        batch: capture_protocol_core::ReplayLvdtBatch,
    ) {
        self.supervisor.test_push_replay_lvdt_batch(batch);
    }

    pub fn submit_replay_request(
        &mut self,
        request: &crate::replay_analysis::ReplayAnalysisRequest,
    ) -> Result<(), BridgeError> {
        self.ensure_admission()?;
        let bytes = crate::replay_analysis_wire::encode_request(request)
            .map_err(BridgeError::ReplayWire)?;
        self.supervisor
            .send_command(bytes)
            .map_err(BridgeError::Supervisor)?;
        self.set_status_line(format!(
            "Replay analysis request {} dispatched.",
            request.request_id.0
        ));
        self.mark_visible();
        Ok(())
    }

    pub fn cancel_replay_export_wire(
        &mut self,
        request: &crate::replay_analysis::ReplayExportCancelRequest,
    ) -> Result<(), BridgeError> {
        self.ensure_admission()?;
        let bytes =
            crate::replay_analysis_wire::encode_cancel(request).map_err(BridgeError::ReplayWire)?;
        self.supervisor
            .send_command(bytes)
            .map_err(BridgeError::Supervisor)?;
        self.set_status_line(format!(
            "Replay export cancel {} dispatched.",
            request.export_request_id.0
        ));
        self.mark_visible();
        Ok(())
    }

    pub fn discovery_snapshot(&self) -> CameraDiscoverySnapshot {
        self.discovery.snapshot()
    }

    pub fn event_job_snapshot(&self) -> NativeEventJobSnapshot {
        self.event_jobs.snapshot()
    }

    pub fn rerun_link_status(&self) -> LinkStatus {
        self.rerun.status()
    }

    pub fn voice_listener_snapshot(&self) -> VoiceListenerSnapshot {
        self.voice.snapshot()
    }

    pub fn shutdown_snapshot(&self) -> ShutdownSnapshot {
        self.shutdown.snapshot()
    }

    pub fn shutdown_outcome(&self) -> Option<ShutdownOutcome> {
        self.shutdown.outcome()
    }

    pub fn agent_fault(&self) -> Option<String> {
        self.agent.fault()
    }

    pub fn agent_bridge_active(&self) -> bool {
        self.agent.is_active()
    }

    pub fn recording_context(&self) -> &capture_protocol_core::recording_context::RecordingContext {
        &self.recording_context
    }

    pub fn set_recording_context(
        &mut self,
        context: capture_protocol_core::recording_context::RecordingContext,
    ) -> Result<(), BridgeError> {
        self.ensure_admission()?;
        context
            .validate()
            .map_err(|source| BridgeError::RecordingContextValidation { source })?;
        self.recording_context = context;
        self.mark_visible();
        Ok(())
    }

    fn apply_effects(&mut self, effects: &[ServiceEffect]) {
        for effect in effects {
            match effect {
                ServiceEffect::Dispatch {
                    generation,
                    sequence,
                    command,
                    source: _source,
                    destination,
                } => {
                    self.dispatch_command(*generation, *sequence, *command, destination.as_ref());
                }
                ServiceEffect::CommandSettled { .. } => {
                    self.mark_visible();
                }
                ServiceEffect::CommandRejected { .. } => {
                    self.mark_visible();
                }
                ServiceEffect::RecordingStarted { destination, .. } => {
                    self.set_status_line(format!("Recording started: {}.", destination.as_str()));
                }
                ServiceEffect::RecordingStopped { destination } => {
                    self.set_status_line(format!("Recording saved: {}.", destination.as_str()));
                }
                ServiceEffect::ContextInvalidated { cause, .. } => {
                    self.set_status_line(format!(
                        "Recording context invalidated: {}.",
                        cause.name()
                    ));
                }
                ServiceEffect::HardwareReconcile { plan } => {
                    if plan.generation != self.last_hardware_generation {
                        self.last_hardware_generation = plan.generation;
                        self.mark_visible();
                    }
                }
                ServiceEffect::SettingsChanged { .. } => {
                    self.set_settings_status("Settings updated.");
                    let enabled = self.service.settings().voice_commands;
                    if enabled != self.last_voice_commands_enabled {
                        self.last_voice_commands_enabled = enabled;
                        if !enabled && self.voice.is_active() {
                            self.request_voice_stop();
                        }
                    }
                    self.mark_visible();
                }
                ServiceEffect::CommandQueued { command, source } => {
                    self.set_status_line(format!(
                        "{} queued from {}.",
                        command.tool_name(),
                        source.name()
                    ));
                }
                ServiceEffect::BridgeClosed { dropped } => {
                    self.set_status_line(format!(
                        "Agent bridge closed; {dropped} queued command(s) dropped."
                    ));
                }
                ServiceEffect::BridgeSnapshotRequested => {
                    self.refresh_agent_publication();
                }
                ServiceEffect::VoiceIgnored { displayed } => {
                    self.set_status_line(format!("Voice input ignored: {displayed}"));
                }
                ServiceEffect::NoticePublished { id, .. } => {
                    if let Some(record) = self.service.notices().record(*id) {
                        self.set_status_line(record.key.message.clone());
                    }
                    self.mark_visible();
                }
                ServiceEffect::NoticeDeduplicated { .. } => {
                    self.mark_visible();
                }
                ServiceEffect::NoticeDismissed { .. } => {
                    self.mark_visible();
                }
                ServiceEffect::NoticeRejected { code } => {
                    self.set_status_line(format!("Notice rejected (code {code})."));
                }
                ServiceEffect::PreparationAdvanced { step, ready } => {
                    self.set_status_line(format!(
                        "Preparation {} completed; recording is {}.",
                        step.name(),
                        if *ready { "ready" } else { "not ready" }
                    ));
                }
                ServiceEffect::PreparationFailed { step } => {
                    self.set_status_line(format!("Preparation failed at {}.", step.name()));
                }
                ServiceEffect::PreparationRetried => {
                    self.set_status_line("Recording preparation retried.");
                }
            }
        }
    }

    fn map_rejection(rejection: ServiceRejection) -> BridgeError {
        match rejection {
            ServiceRejection::Settings(error) => BridgeError::Settings(error),
            ServiceRejection::Recording(error) => BridgeError::Recording(error),
            ServiceRejection::Preparation(error) => BridgeError::Preparation(error),
            ServiceRejection::BridgeIntent(error) => BridgeError::BridgeIntent(error),
            ServiceRejection::BridgeQueue(error) => BridgeError::BridgeQueue(error),
            ServiceRejection::VoiceDisabled => BridgeError::VoiceDisabled,
            other => BridgeError::Service(other),
        }
    }

    fn run_service_input(
        &mut self,
        input: ServiceInput,
    ) -> Result<Vec<ServiceEffect>, BridgeError> {
        let ServiceResult { effects, rejection } = self.service.handle(input);
        self.apply_effects(&effects);
        match rejection {
            Some(rejection) => Err(Self::map_rejection(rejection)),
            None => Ok(effects),
        }
    }

    fn run_internal_with_rejection(&mut self, input: ServiceInput) -> Option<ServiceRejection> {
        let ServiceResult { effects, rejection } = self.service.handle(input);
        self.apply_effects(&effects);
        if rejection.is_some() {
            self.internal_rejections = self.internal_rejections.saturating_add(1);
        }
        rejection
    }

    fn run_internal(&mut self, input: ServiceInput) {
        let _rejection_recorded = self.run_internal_with_rejection(input);
    }

    fn dispatch_command(
        &mut self,
        generation: SessionGeneration,
        sequence: CommandSequence,
        command: ServiceCommand,
        destination: Option<&RecordingDestination>,
    ) {
        let snapshot = self.supervisor.snapshot();
        let baseline_sequence = snapshot
            .diagnostic_sequence()
            .filter(|sequence| *sequence != 0);
        let accumulation_ms = self.service.settings().accumulation_ms;
        let resolved_destination = match (command, destination) {
            (ServiceCommand::StartRecording, destination) => {
                let raw = destination
                    .map(RecordingDestination::as_str)
                    .unwrap_or_else(|| self.service.settings().output_dir.as_str());
                Some(resolve_recording_path(raw, timestamp_millis(self.clock)))
            }
            _ => None,
        };
        let encoded = encode_service_command(
            command,
            resolved_destination.as_deref(),
            accumulation_ms,
            &self.recording_context,
        );
        let packet = match encoded {
            Ok(packet) => packet,
            Err(error) => {
                self.reject_pending_command(generation, sequence, error.to_string());
                return;
            }
        };
        match self.supervisor.send_command(packet) {
            Ok(()) => {
                if self.pending_commands.len() >= MAX_PENDING_COMMANDS {
                    self.pending_command_overflow = self.pending_command_overflow.saturating_add(1);
                } else {
                    self.pending_commands.push_back(PendingCommand {
                        generation,
                        sequence,
                        command,
                        baseline_sequence,
                        deadline: None,
                    });
                }
                self.mark_visible();
            }
            Err(error) => {
                self.reject_pending_command(generation, sequence, error.to_string());
            }
        }
    }

    fn reject_pending_command(
        &mut self,
        generation: SessionGeneration,
        sequence: CommandSequence,
        reason: String,
    ) {
        self.run_internal(ServiceInput::RejectCommand {
            generation,
            sequence,
            reason,
        });
        self.mark_visible();
    }

    fn submit_command_from_source(
        &mut self,
        command: ServiceCommand,
        source: CommandSource,
        destination: Option<&str>,
    ) -> Result<(), BridgeError> {
        self.ensure_admission()?;
        if command == ServiceCommand::StartRecording {
            if let Some(destination) = destination {
                let generation = self.service.state_view().session_generation;
                let sequence =
                    CommandSequence::new(self.service.state_view().last_sequence.saturating_add(1));
                let recording_destination = RecordingDestination::new(destination.to_owned())
                    .map_err(BridgeError::Recording)?;
                self.run_service_input(ServiceInput::AdmitCommand {
                    request: CommandRequest::RecordingStart {
                        sequence,
                        generation,
                        source,
                        destination: recording_destination,
                    },
                })
                .map(|_| ())
            } else {
                self.run_service_input(ServiceInput::SubmitCommand { command, source })
                    .map(|_| ())
            }
        } else {
            self.run_service_input(ServiceInput::SubmitCommand { command, source })
                .map(|_| ())
        }
    }

    pub fn submit_command(
        &mut self,
        command: ServiceCommand,
        destination: Option<&str>,
    ) -> Result<(), BridgeError> {
        self.submit_command_from_source(command, CommandSource::Ui, destination)
    }

    pub fn submit_raw_worker_command(&mut self, packet: Vec<u8>) -> Result<(), BridgeError> {
        self.ensure_admission()?;
        self.supervisor
            .send_command(packet)
            .map_err(BridgeError::Supervisor)?;
        self.mark_visible();
        Ok(())
    }

    pub fn pause_preview(&mut self) -> Result<(), BridgeError> {
        self.submit_command(ServiceCommand::PausePreview, None)
    }

    pub fn resume_preview(&mut self) -> Result<(), BridgeError> {
        self.submit_command(ServiceCommand::ResumePreview, None)
    }

    pub fn toggle_preview(&mut self) -> Result<(), BridgeError> {
        let paused = self
            .preview_paused()
            .ok_or(BridgeError::PreviewUnavailable)?;
        if paused {
            self.resume_preview()
        } else {
            self.pause_preview()
        }
    }

    pub fn start_recording(&mut self, destination: Option<&str>) -> Result<(), BridgeError> {
        self.ensure_admission()?;
        if self.bench_preparation_active.is_some() {
            return Err(BridgeError::InvalidInput(
                "Recording preparation is already active.",
            ));
        }
        let plan = self.service.reconcile_plan().clone();
        let preparation = plan.preparation;
        if !preparation.any() {
            return self.submit_command_from_source(
                ServiceCommand::StartRecording,
                CommandSource::Ui,
                destination,
            );
        }
        if self.service.preparation().failure().is_some() {
            self.retry_preparation()?;
        }
        self.bench_preparation_view = BridgeRecordingPreparation::Idle;
        let destination_owned = destination.map(str::to_owned);
        let destination_display = destination_owned
            .as_ref()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(self.service.settings().output_dir.clone()));
        let targets = BenchInstrumentTargets::from_sections(
            plan.requirements.wavegen_required(),
            plan.requirements.scope_required(),
        );
        let preset = self.bench_requested_config.preset;
        let preset_summary = bench_preset_summary(targets, &preset);
        if preparation.calibrate_hot_pixels {
            self.fail_bench_preparation_immediate(
                BridgePreparationStage::CalibratingHotPixels,
                "Hot-pixel pre-calibration is not connected to the Rune capture worker yet. Disable Pre-calibrate pixels in Settings, then start recording again.".to_owned(),
            );
            return Ok(());
        }
        let first_stage = if preparation.darken_displays {
            BridgePreparationStage::DarkeningDisplays
        } else {
            BridgePreparationStage::ArmingBench
        };
        if let Err(error) = (BenchConfig { targets, preset }).validate() {
            self.fail_bench_preparation_immediate(
                first_stage,
                format!("Bench preset is invalid: {error}"),
            );
            return Ok(());
        }
        if !self.bench.has_session() {
            self.bench.ensure_started();
        }
        if !self.bench.has_session() {
            self.fail_bench_preparation_immediate(
                first_stage,
                "The bench instrument worker is unavailable. Check the USB connections, then start recording again.".to_owned(),
            );
            return Ok(());
        }
        self.bench.set_desired_for_arm(targets, preset);
        let deadline = self.clock + BRIDGE_RECORDING_PREPARATION_TIMEOUT_SECONDS;
        if preparation.darken_displays {
            match self.bench.darken_displays() {
                Ok(generation) => {
                    self.bench_preparation_active = Some(ActiveBenchPreparation {
                        stage: BridgePreparationStage::DarkeningDisplays,
                        destination: destination_owned,
                        targets,
                        preset,
                        display_generation_required: Some(generation),
                        arm_generation: None,
                        arm_started: false,
                        darken_started: true,
                        deadline,
                    });
                    self.bench_preparation_view = BridgeRecordingPreparation::Active {
                        stage: BridgePreparationStage::DarkeningDisplays,
                        destination: destination_display,
                        preset_summary,
                    };
                    self.set_status_line("Preparing recording: darkening bench displays…");
                    self.mark_visible();
                    Ok(())
                }
                Err(error) => {
                    self.fail_bench_preparation_immediate(
                        BridgePreparationStage::DarkeningDisplays,
                        error.to_string(),
                    );
                    Ok(())
                }
            }
        } else {
            self.bench_preparation_active = Some(ActiveBenchPreparation {
                stage: BridgePreparationStage::ArmingBench,
                destination: destination_owned,
                targets,
                preset,
                display_generation_required: None,
                arm_generation: None,
                arm_started: false,
                darken_started: false,
                deadline,
            });
            self.bench_preparation_view = BridgeRecordingPreparation::Active {
                stage: BridgePreparationStage::ArmingBench,
                destination: destination_display,
                preset_summary,
            };
            self.begin_bench_arming();
            Ok(())
        }
    }

    fn begin_bench_arming(&mut self) {
        let Some(active) = self.bench_preparation_active.as_ref() else {
            return;
        };
        let targets = active.targets;
        let preset = active.preset;
        let deadline = self.clock + BRIDGE_RECORDING_PREPARATION_TIMEOUT_SECONDS;
        if let Some(active) = self.bench_preparation_active.as_mut() {
            active.stage = BridgePreparationStage::ArmingBench;
            active.arm_started = true;
            active.deadline = deadline;
        }
        self.bench.set_desired_for_arm(targets, preset);
        match self.bench.arm_for_recording(targets, preset) {
            Ok(generation) => {
                if let Some(active) = self.bench_preparation_active.as_mut() {
                    active.arm_generation = Some(generation);
                }
                self.set_status_line("Preparing recording: arming bench instruments…");
                self.mark_visible();
            }
            Err(error) => {
                self.fail_active_bench_preparation(error.to_string());
            }
        }
    }

    fn complete_core_preparation_step(
        &mut self,
        step: app_service_core::PreparationStep,
    ) -> Result<(), BridgeError> {
        if self.service.preparation().progress().is_completed(step) {
            return Ok(());
        }
        self.complete_preparation_step(step)
    }

    fn fail_core_preparation(&mut self, message: String) {
        let next = self.service.preparation().next_step();
        if let Some(step) = next {
            if let Err(error) = self.fail_preparation_step(step, message.clone()) {
                self.set_status_line(format!("{message} ({error})"));
            }
        } else {
            self.set_status_line(message);
        }
        self.mark_visible();
    }

    fn fail_bench_preparation_immediate(
        &mut self,
        stage: BridgePreparationStage,
        mut message: String,
    ) {
        if let Err(error) = self.bench.fence_arm() {
            message.push_str(&format!(" Wavegen cleanup failed: {error}."));
        }
        if self.bench.has_session()
            && let Err(error) = self.bench.restore_displays()
        {
            message.push_str(&format!(" Display restore failed: {error}."));
        }
        self.bench_preparation_view = BridgeRecordingPreparation::Failed {
            stage,
            message: message.clone(),
        };
        self.fail_core_preparation(message);
    }

    fn fail_active_bench_preparation(&mut self, mut message: String) {
        let Some(active) = self.bench_preparation_active.take() else {
            return;
        };
        if active.arm_started
            && let Err(error) = self.bench.fence_arm()
        {
            message.push_str(&format!(" Wavegen cleanup failed: {error}."));
        }
        if active.darken_started
            && let Err(error) = self.bench.restore_displays()
        {
            message.push_str(&format!(" Display restore failed: {error}."));
        }
        self.bench_preparation_view = BridgeRecordingPreparation::Failed {
            stage: active.stage,
            message: message.clone(),
        };
        self.fail_core_preparation(message);
    }

    fn finish_bench_preparation(&mut self) {
        let Some(active) = self.bench_preparation_active.take() else {
            return;
        };
        let destination = active.destination.clone();
        match self.submit_command_from_source(
            ServiceCommand::StartRecording,
            CommandSource::Ui,
            destination.as_deref(),
        ) {
            Ok(()) => {
                self.bench_preparation_view = BridgeRecordingPreparation::Idle;
                self.bench.finish_preparation_arm();
                if active.darken_started {
                    self.bench_darkened_for_recording = true;
                }
                self.last_recording_active = true;
                self.mark_visible();
            }
            Err(error) => {
                let mut message = format!("Could not start recording: {error}");
                if active.arm_started
                    && let Err(error) = self.bench.fence_arm()
                {
                    message.push_str(&format!(" Wavegen cleanup failed: {error}."));
                }
                if active.darken_started
                    && let Err(error) = self.bench.restore_displays()
                {
                    message.push_str(&format!(" Display restore failed: {error}."));
                }
                self.bench_preparation_view = BridgeRecordingPreparation::Failed {
                    stage: active.stage,
                    message: message.clone(),
                };
                self.fail_core_preparation(message);
            }
        }
    }

    fn advance_bench_preparation(&mut self, clock: f64) {
        let Some(active) = self.bench_preparation_active.as_ref() else {
            return;
        };
        let stage = active.stage;
        let deadline = active.deadline;
        let targets = active.targets;
        let preset = active.preset;
        let display_generation = active.display_generation_required;
        let arm_generation = active.arm_generation;
        if clock >= deadline {
            self.fail_active_bench_preparation(
                "Timed out waiting for bench instruments to verify over USB. Check their connections, then start recording again."
                    .to_owned(),
            );
            return;
        }
        let update = self.bench.update().clone();
        match stage {
            BridgePreparationStage::CalibratingHotPixels => {}
            BridgePreparationStage::DarkeningDisplays => {
                let Some(display_generation) = display_generation else {
                    return;
                };
                if let Err(error) = native_instruments::recording_display_gate_for_generation(
                    true,
                    display_generation,
                    &update,
                ) {
                    let terminal = update.display_generation >= display_generation
                        && (matches!(
                            update.wavegen_display,
                            InstrumentDisplayState::Unreachable
                                | InstrumentDisplayState::Failed { .. }
                        ) || matches!(
                            update.scope_display,
                            InstrumentDisplayState::Unreachable
                                | InstrumentDisplayState::Failed { .. }
                        ));
                    if terminal {
                        self.fail_active_bench_preparation(error);
                    }
                    return;
                }
                if let Err(error) = self.complete_core_preparation_step(
                    app_service_core::PreparationStep::DarkenDisplays,
                ) {
                    self.fail_active_bench_preparation(error.to_string());
                    return;
                }
                if targets.is_empty() {
                    self.finish_bench_preparation();
                } else {
                    self.begin_bench_arming();
                }
            }
            BridgePreparationStage::ArmingBench => {
                if let Some(display_generation) = display_generation
                    && let Err(error) = native_instruments::recording_display_gate_for_generation(
                        true,
                        display_generation,
                        &update,
                    )
                {
                    self.fail_active_bench_preparation(error);
                    return;
                }
                let Some(arm_generation) = arm_generation else {
                    return;
                };
                match native_instruments::recording_setup_gate(
                    targets,
                    arm_generation,
                    &preset,
                    &update,
                ) {
                    Ok(()) => {
                        if let Err(error) = self.complete_core_preparation_step(
                            app_service_core::PreparationStep::ArmBench,
                        ) {
                            self.fail_active_bench_preparation(error.to_string());
                            return;
                        }
                        self.finish_bench_preparation();
                    }
                    Err(error) => {
                        if update.setup_generation >= arm_generation {
                            self.fail_active_bench_preparation(error);
                        }
                    }
                }
            }
        }
    }

    fn sync_recording_bench_lifecycle(&mut self) -> bool {
        let active = self.recording_context_locked();
        let mut changed = false;
        if self.last_recording_active && !active && self.bench_darkened_for_recording {
            self.bench_darkened_for_recording = false;
            if let Err(error) = self.bench.restore_displays() {
                self.set_status_line(format!("Could not restore bench displays: {error}"));
            }
            changed = true;
            self.mark_visible();
        }
        self.last_recording_active = active;
        changed
    }

    pub fn stop_recording(&mut self) -> Result<(), BridgeError> {
        self.submit_command(ServiceCommand::StopRecording, None)
    }

    pub fn start_rerun_stream(&mut self) -> Result<(), BridgeError> {
        self.submit_command(ServiceCommand::StartRerunStream, None)
    }

    pub fn stop_rerun_stream(&mut self) -> Result<(), BridgeError> {
        self.submit_command(ServiceCommand::StopRerunStream, None)
    }

    pub fn toggle_rerun(&mut self) -> Result<(), BridgeError> {
        match self.supervisor.snapshot().visualization_phase() {
            Some(wire::VisualizationPhase::Disabled | wire::VisualizationPhase::Failed) => {
                self.start_rerun_stream()
            }
            Some(wire::VisualizationPhase::Connecting | wire::VisualizationPhase::Connected) => {
                self.stop_rerun_stream()
            }
            None => Err(BridgeError::InvalidInput("rerun status is unavailable")),
        }
    }

    pub fn start_source(
        &mut self,
        request: SourceLaunchRequest,
        preview_fps: u16,
    ) -> Result<(), BridgeError> {
        self.ensure_admission()?;
        if self.service.recording().is_active()
            || self.service.recording().pending_sequence().is_some()
        {
            return Err(BridgeError::SourceBusyRecording);
        }
        let source = request.source();
        let accumulation_ms = self.service.settings().accumulation_ms;
        let arguments = match &request {
            SourceLaunchRequest::Camera => {
                capture_worker_arguments(Source::Camera, accumulation_ms, preview_fps)
            }
            SourceLaunchRequest::Synthetic => {
                capture_worker_arguments(Source::Synthetic, accumulation_ms, preview_fps)
            }
            SourceLaunchRequest::Replay { path, playback } => replay_worker_arguments(
                path,
                accumulation_ms,
                preview_fps,
                playback.start_us,
                playback.end_us_exclusive,
                playback.looping,
            ),
        }
        .map_err(BridgeError::Supervisor)?;
        if let SourceLaunchRequest::Replay { .. } = &request {
            self.rerun
                .configure(None)
                .map_err(|error| BridgeError::Rerun(error))?;
        }
        let launch = SupervisorLaunch {
            program: default_worker_program(source),
            args: arguments,
            source,
        };
        self.supervisor
            .start_session(launch)
            .map_err(BridgeError::Supervisor)?;
        if let SourceLaunchRequest::Replay { path, .. } = request {
            self.replay.bind_source(path);
        } else {
            self.replay.clear_source();
        }
        self.pending_commands.clear();
        self.last_session_generation = 0;
        self.run_internal(ServiceInput::ObserveSource {
            source: map_source(source),
        });
        self.set_status_line(format!("Starting {} preview…", source.label()));
        self.mark_visible();
        Ok(())
    }

    pub fn start_camera(&mut self) -> Result<(), BridgeError> {
        self.start_source(SourceLaunchRequest::Camera, DEFAULT_PREVIEW_FPS)
    }

    pub fn start_synthetic(&mut self) -> Result<(), BridgeError> {
        self.start_source(SourceLaunchRequest::Synthetic, DEFAULT_PREVIEW_FPS)
    }

    pub fn start_replay(
        &mut self,
        path: PathBuf,
        playback: ReplayPlaybackOptions,
        preview_fps: u16,
    ) -> Result<(), BridgeError> {
        self.start_source(SourceLaunchRequest::Replay { path, playback }, preview_fps)
    }

    pub fn stop_source(&mut self) -> Result<bool, BridgeError> {
        self.ensure_admission()?;
        let stopped = self
            .supervisor
            .stop_session()
            .map_err(BridgeError::Supervisor)?;
        if stopped {
            self.set_status_line("Stopping capture…");
        }
        Ok(stopped)
    }

    pub fn reconnect_piezo(&mut self) -> Result<(), BridgeError> {
        self.ensure_admission()?;
        let snapshot = self.supervisor.snapshot();
        if snapshot.phase != SupervisorPhase::Running || snapshot.source != Some(Source::Camera) {
            return Err(BridgeError::InvalidInput(
                "start the camera preview before reconnecting the piezo",
            ));
        }
        let packet = encode_simple_command(CommandKind::ReconnectPiezo).map_err(|source| {
            BridgeError::Supervisor(SupervisorError::CommandEncoding { source })
        })?;
        self.supervisor
            .send_command(packet)
            .map_err(BridgeError::Supervisor)?;
        self.set_status_line("Reconnecting piezo…");
        self.mark_visible();
        Ok(())
    }

    pub fn reconnect_all_hardware(&mut self) -> Result<u64, BridgeError> {
        self.ensure_admission()?;
        self.discovery.reset_auto_connect();
        let generation = self
            .discovery
            .begin_search()
            .map_err(BridgeError::Discovery)?;
        self.set_status_line("Searching for cameras…");
        self.mark_visible();
        Ok(generation)
    }

    pub fn start_camera_discovery(&mut self) -> Result<u64, BridgeError> {
        self.ensure_admission()?;
        let generation = self
            .discovery
            .begin_search()
            .map_err(BridgeError::Discovery)?;
        self.set_status_line("Searching for cameras…");
        self.mark_visible();
        Ok(generation)
    }

    pub fn cancel_camera_discovery(&mut self) -> bool {
        let changed = self.discovery.cancel_search();
        if changed {
            self.mark_visible();
        }
        changed
    }

    pub fn begin_camera_auto_connect_attempt(&mut self) -> u64 {
        self.discovery.begin_auto_connect_attempt()
    }

    pub fn record_camera_auto_connect_failure(
        &mut self,
        generation: u64,
        clock: f64,
        class: AutoConnectFailureClass,
    ) -> Option<f64> {
        let deadline = self
            .discovery
            .record_auto_connect_failure(generation, clock, class);
        if deadline.is_some() {
            self.mark_visible();
        }
        deadline
    }

    pub fn reset_camera_auto_connect(&mut self) -> bool {
        let changed = self.discovery.reset_auto_connect();
        if changed {
            self.mark_visible();
        }
        changed
    }

    pub fn request_manual_camera_connect(
        &mut self,
        selector: Option<CameraSelector>,
    ) -> Result<CameraCandidate, BridgeError> {
        self.ensure_admission()?;
        let candidate = self
            .discovery
            .request_manual_connect(selector)
            .map_err(BridgeError::Discovery)?;
        self.set_status_line(format!("Selected camera {}.", candidate.display_name));
        self.mark_visible();
        Ok(candidate)
    }

    pub fn resolve_camera_ambiguity(
        &mut self,
        generation: u64,
        selector: CameraSelector,
    ) -> Result<CameraCandidate, BridgeError> {
        self.ensure_admission()?;
        let candidate = self
            .discovery
            .resolve_ambiguity(generation, selector)
            .map_err(BridgeError::Discovery)?;
        self.set_status_line(format!("Selected camera {}.", candidate.display_name));
        self.mark_visible();
        Ok(candidate)
    }

    pub fn set_hardware_presence(
        &mut self,
        domain: HardwareDomain,
        presence: HardwarePresence,
    ) -> Result<(), BridgeError> {
        self.ensure_admission()?;
        if self.discovery.set_observed_domain(domain, presence) {
            self.refresh_hardware_observation();
            self.emit_discovery_snapshot();
        }
        Ok(())
    }

    pub fn set_hardware_observation(
        &mut self,
        observation: HardwareObservation,
    ) -> Result<(), BridgeError> {
        self.ensure_admission()?;
        if self.discovery.set_observation(observation) {
            self.refresh_hardware_observation();
            self.emit_discovery_snapshot();
        }
        Ok(())
    }

    pub fn observe_calibration(&mut self, revision: u64) -> Result<(), BridgeError> {
        self.ensure_admission()?;
        self.run_service_input(ServiceInput::ObserveCalibration { revision })
            .map(|_| ())
    }

    pub fn complete_preparation_step(
        &mut self,
        step: app_service_core::PreparationStep,
    ) -> Result<(), BridgeError> {
        self.ensure_admission()?;
        self.run_service_input(ServiceInput::PreparationStep { step })
            .map(|_| ())
    }

    pub fn fail_preparation_step(
        &mut self,
        step: app_service_core::PreparationStep,
        reason: String,
    ) -> Result<(), BridgeError> {
        self.ensure_admission()?;
        self.run_service_input(ServiceInput::PreparationFailed { step, reason })
            .map(|_| ())
    }

    pub fn retry_preparation(&mut self) -> Result<(), BridgeError> {
        self.ensure_admission()?;
        self.run_service_input(ServiceInput::PreparationRetry)
            .map(|_| ())
    }

    pub fn request_replay_analysis(
        &mut self,
        operation: ReplayAnalysisOperation,
    ) -> Result<ReplayRequestId, BridgeError> {
        self.ensure_admission()?;
        let generation = self.supervisor.snapshot().session_generation;
        let (request_id, packet) = self
            .replay
            .prepare_request(generation, operation)
            .map_err(BridgeError::Replay)?;
        if let Err(error) = self.supervisor.send_command(packet) {
            self.replay.abandon_request(request_id);
            return Err(BridgeError::Supervisor(error));
        }
        self.set_status_line(format!(
            "Replay analysis request {} dispatched.",
            request_id.raw()
        ));
        self.mark_visible();
        Ok(request_id)
    }

    pub fn cancel_replay_export(
        &mut self,
        export_request_id: ReplayRequestId,
    ) -> Result<(), BridgeError> {
        self.ensure_admission()?;
        let generation = self.supervisor.snapshot().session_generation;
        let packet = self
            .replay
            .prepare_cancel(generation, export_request_id)
            .map_err(BridgeError::Replay)?;
        self.supervisor
            .send_command(packet)
            .map_err(BridgeError::Supervisor)?;
        self.set_status_line(format!(
            "Replay export cancel {} dispatched.",
            export_request_id.raw()
        ));
        self.mark_visible();
        Ok(())
    }

    pub fn apply_settings(&mut self, commands: Vec<SettingsCommand>) -> Result<(), BridgeError> {
        self.ensure_admission()?;
        match self.run_service_input(ServiceInput::ApplySettings { commands }) {
            Ok(_) => {
                self.set_settings_status("Settings updated.");
                Ok(())
            }
            Err(error) => {
                self.set_settings_status(format!("Settings change rejected: {error}"));
                Err(error)
            }
        }
    }

    pub fn apply_loaded_settings(
        &mut self,
        settings: Settings,
        recovered_corrupt: bool,
    ) -> Result<(), BridgeError> {
        self.ensure_admission()?;
        let issues_recovered = recovered_corrupt;
        self.run_service_input(ServiceInput::LoadSettings {
            settings: Box::new(settings),
            recovered_corrupt,
        })?;
        self.set_settings_status(if issues_recovered {
            "Settings recovered from invalid persisted data."
        } else {
            "Settings loaded."
        });
        Ok(())
    }

    pub fn request_settings_load(&mut self) -> Result<u64, BridgeError> {
        self.ensure_admission()?;
        let generation = self.settings_io.request_load()?;
        self.last_settings_load_generation = Some(generation);
        self.set_settings_status("Loading settings…");
        Ok(generation)
    }

    pub fn request_save_settings(&mut self) -> Result<u64, BridgeError> {
        self.ensure_admission()?;
        let settings = self.service.settings().clone();
        let generation = self.settings_io.request_save(settings)?;
        self.last_settings_save_generation = Some(generation);
        self.set_settings_status("Saving settings…");
        Ok(generation)
    }

    pub fn start_event_job(
        &mut self,
        kind: NativeEventJobKind,
        source: PathBuf,
        destination: Option<PathBuf>,
    ) -> Result<u64, BridgeError> {
        self.ensure_admission()?;
        let id = self
            .event_jobs
            .start(kind, source, destination)
            .map_err(BridgeError::EventJob)?;
        self.set_status_line(format!("Starting event job: {}.", kind.label()));
        self.mark_visible();
        Ok(id)
    }

    pub fn cancel_event_job(&mut self) -> Result<bool, BridgeError> {
        self.ensure_admission()?;
        let cancelled = self.event_jobs.cancel().map_err(BridgeError::EventJob)?;
        if cancelled {
            self.set_status_line("Cancelling event job…");
            self.mark_visible();
        }
        Ok(cancelled)
    }

    pub fn configure_rerun_link(
        &mut self,
        target: Option<RerunLinkTarget>,
    ) -> Result<bool, BridgeError> {
        self.ensure_admission()?;
        let changed = self
            .rerun
            .configure(target.clone())
            .map_err(BridgeError::Rerun)?;
        if changed {
            let line = match target {
                Some(target) => format!("Linking replay playback to {}.", target.endpoint),
                None => "Replay playback link disabled.".to_owned(),
            };
            self.set_status_line(line);
            self.mark_visible();
        }
        Ok(changed)
    }

    pub fn submit_rerun_cursor(&mut self, sensor_time_us: u64, playing: bool) -> bool {
        self.rerun.submit(sensor_time_us, playing)
    }

    pub fn start_agent_bridge(&mut self, socket_path: PathBuf) -> Result<(), BridgeError> {
        self.ensure_admission()?;
        self.agent.start(socket_path).map_err(BridgeError::Agent)?;
        self.set_status_line("Agent bridge listening.");
        Ok(())
    }

    pub fn stop_agent_bridge(&mut self) {
        self.agent.stop();
        self.set_status_line("Agent bridge stopped.");
    }

    pub fn submit_bridge_tool_call(
        &mut self,
        tool: &str,
        destination: Option<&str>,
    ) -> Result<(), BridgeError> {
        self.ensure_admission()?;
        self.run_service_input(ServiceInput::BridgeToolCall {
            tool: tool.to_owned(),
            destination: destination.map(str::to_owned),
        })
        .map(|_| ())
    }

    pub fn submit_agent_command(
        &mut self,
        command: ServiceCommand,
        destination: Option<&str>,
    ) -> Result<(), BridgeError> {
        self.submit_command_from_source(command, CommandSource::Mcp, destination)
    }

    pub fn agent_snapshot(&mut self) -> Option<AgentSnapshotEnvelope> {
        self.refresh_agent_publication();
        self.agent.envelope_at(now_unix_ms())
    }

    pub fn start_voice_listener(&mut self) -> Result<u64, BridgeError> {
        self.ensure_admission()?;
        let generation = self.voice.start().map_err(BridgeError::Voice)?;
        self.set_status_line("Starting voice listener…");
        self.mark_visible();
        Ok(generation)
    }

    pub fn stop_voice_listener(&mut self) -> Result<bool, BridgeError> {
        self.ensure_admission()?;
        let stopped = self.voice.stop().map_err(BridgeError::Voice)?;
        if stopped {
            self.set_status_line("Stopping voice listener…");
            self.mark_visible();
        }
        Ok(stopped)
    }

    pub fn set_voice_window_active(&mut self, active: bool) -> bool {
        let changed = self.voice.set_window_active(active);
        if changed {
            let snapshot = self.voice.snapshot();
            self.set_status_line(snapshot.status.message());
            self.mark_visible();
        }
        changed
    }

    pub fn queue_voice_transcript(&mut self, transcript: String) -> Result<(), BridgeError> {
        self.ensure_admission()?;
        self.voice
            .push_transcript(transcript)
            .map_err(BridgeError::Voice)
    }

    pub fn submit_voice_transcript(&mut self, transcript: &str) -> Result<(), BridgeError> {
        self.ensure_admission()?;
        self.run_service_input(ServiceInput::VoiceTranscript {
            transcript: transcript.to_owned(),
        })
        .map(|_| ())
    }

    pub fn request_shutdown(&mut self, intent: ShutdownIntent, clock: f64) -> ShutdownAction {
        match self.shutdown.outcome() {
            Some(ShutdownOutcome::Approved) => return ShutdownAction::Approved,
            Some(ShutdownOutcome::Rejected(reason)) => {
                return ShutdownAction::Rejected(reason);
            }
            None => {}
        }
        let (generation, _deadline) = self.shutdown.begin(intent, clock);
        self.admission_closed = true;
        self.set_status_line(format!("{} requested; closing capture…", intent.label()));
        self.mark_visible();
        match self.supervisor.stop_session() {
            Ok(_stopped) => {}
            Err(error) => {
                self.set_status_line(format!("Capture stop request failed: {error}"));
            }
        }
        self.event_jobs.shutdown();
        self.voice.shutdown();
        self.agent.stop();
        self.rerun.shutdown();
        self.discovery.cancel_search();
        let mut cleanup_error = None;
        if let Some(active) = self.bench_preparation_active.take() {
            if active.arm_started
                && let Err(error) = self.bench.fence_arm()
            {
                cleanup_error = Some(format!("Shutdown wavegen cleanup failed: {error}"));
            }
            if active.darken_started
                && let Err(error) = self.bench.restore_displays()
            {
                cleanup_error = Some(format!("Shutdown display restore failed: {error}"));
            }
            self.bench_preparation_view = BridgeRecordingPreparation::Idle;
        }
        if let Some(error) = cleanup_error {
            self.set_status_line(error);
        }
        self.bench.shutdown();
        let snapshot = self.supervisor.snapshot();
        if !snapshot.phase.is_active() {
            self.shutdown.note_cleanup_settled(generation);
        }
        ShutdownAction::Wait
    }

    pub fn poll_shutdown(&mut self, clock: f64) -> ShutdownAction {
        if !self.shutdown.is_waiting() {
            return match self.shutdown.outcome() {
                Some(ShutdownOutcome::Approved) => ShutdownAction::Approved,
                Some(ShutdownOutcome::Rejected(reason)) => ShutdownAction::Rejected(reason),
                None => ShutdownAction::None,
            };
        }
        let generation = self.shutdown.generation();
        let supervisor_idle = !self.supervisor.snapshot().phase.is_active();
        let jobs_idle = !self.event_jobs.snapshot().status.is_active();
        let voice_idle = !self.voice.is_active();
        let agent_idle = !self.agent.is_active();
        let discovery_idle = !self.discovery.snapshot().status.is_searching();
        let bench_idle = self.bench.is_shutdown_settled();
        let settled = supervisor_idle
            && jobs_idle
            && voice_idle
            && agent_idle
            && discovery_idle
            && bench_idle;
        if settled {
            self.shutdown.note_cleanup_settled(generation);
        }
        match self.shutdown.advance(clock) {
            ShutdownAction::Approved => {
                if !self.shutdown_finalized {
                    self.shutdown_finalized = true;
                    let ServiceResult { effects, rejection } =
                        self.service.handle(ServiceInput::BridgeClosed);
                    self.apply_effects(&effects);
                    if rejection.is_some() {
                        self.internal_rejections = self.internal_rejections.saturating_add(1);
                    }
                }
                self.set_status_line("Closed.");
                ShutdownAction::Approved
            }
            ShutdownAction::Rejected(reason) => {
                if self.shutdown.reopen_after_rejection() {
                    self.reopen_derived_after_rejected_shutdown();
                    self.admission_closed = false;
                    self.set_status_line(format!("Close cancelled: {}.", reason.label()));
                    self.mark_visible();
                }
                ShutdownAction::Rejected(reason)
            }
            _ => ShutdownAction::Wait,
        }
    }

    pub fn reopen_after_rejected_shutdown(&mut self) -> bool {
        if self.shutdown.reopen_after_rejection() {
            self.reopen_derived_after_rejected_shutdown();
            self.admission_closed = false;
            self.set_status_line("Close cancelled.");
            self.mark_visible();
            true
        } else {
            false
        }
    }

    fn reopen_derived_after_rejected_shutdown(&mut self) {
        self.event_jobs.reopen_after_rejected_shutdown();
        self.voice.reopen_after_rejected_shutdown();
        self.rerun.reopen_after_rejected_shutdown();
        self.bench_config_pending = true;
        self.try_apply_bench_configuration();
    }

    fn request_voice_stop(&mut self) {
        match self.voice.stop() {
            Ok(_stopped) => {}
            Err(error) => {
                self.set_status_line(format!("Voice listener stop failed: {error}"));
            }
        }
    }

    fn sync_discovery_snapshot(&mut self, snapshot: &CameraDiscoverySnapshot) {
        self.agent_discovery = Some(AgentCachedDiscovery::from_snapshot(snapshot));
        let status_line = match &snapshot.status {
            CameraDiscoveryStatus::Unknown => "Camera discovery idle.".to_owned(),
            CameraDiscoveryStatus::Searching => "Searching for cameras…".to_owned(),
            CameraDiscoveryStatus::Detected(candidates) => {
                let supported: Vec<&CameraCandidate> = candidates
                    .iter()
                    .filter(|candidate| candidate.supported)
                    .collect();
                match supported.as_slice() {
                    [camera] => format!("Detected {}.", camera.display_name),
                    [] => "Detected unsupported cameras only.".to_owned(),
                    cameras => format!(
                        "Detected {} supported cameras; select one explicitly.",
                        cameras.len()
                    ),
                }
            }
            CameraDiscoveryStatus::NotFound => "No camera detected.".to_owned(),
            CameraDiscoveryStatus::Failed(message) => {
                format!("Camera discovery failed: {message}")
            }
        };
        self.set_status_line(status_line);
        self.refresh_hardware_observation();
    }

    fn emit_discovery_snapshot(&mut self) {
        let snapshot = self.discovery.snapshot();
        self.last_discovery_revision = snapshot.revision;
        self.sync_discovery_snapshot(&snapshot);
        self.mark_visible();
    }

    fn refresh_hardware_observation(&mut self) {
        let mut observation = self.discovery.hardware_observation();
        let snapshot = self.supervisor.snapshot();
        if snapshot.source == Some(Source::Camera)
            && matches!(
                snapshot.phase,
                SupervisorPhase::Starting | SupervisorPhase::Running
            )
        {
            observation.camera = HardwarePresence::Available;
        }
        if let Some(presence) = self.bench.presence() {
            observation.waveform_generator = presence.waveform_generator;
            observation.oscilloscope = presence.oscilloscope;
            observation.display = presence.display;
        }
        if observation == self.hardware_observation {
            return;
        }
        self.hardware_observation = observation;
        let ServiceResult { effects, rejection } = self
            .service
            .handle(ServiceInput::ObserveHardware { observation });
        self.apply_effects(&effects);
        if rejection.is_some() {
            self.internal_rejections = self.internal_rejections.saturating_add(1);
        }
    }

    fn refresh_agent_publication(&mut self) {
        let revision = self.supervisor.revision();
        if self.last_agent_publication_revision == Some(revision) {
            return;
        }
        let snapshot = self.supervisor.snapshot();
        self.publish_agent_for_snapshot(&snapshot);
        self.last_agent_publication_revision = Some(revision);
    }

    fn publish_agent_for_snapshot(&mut self, snapshot: &SupervisorSnapshot) {
        if let Some(frame) = snapshot.latest_frame.as_ref()
            && self.last_paint_sequence != Some(frame.sequence)
        {
            self.last_paint_sequence = Some(frame.sequence);
            self.last_paint = Some(AgentPaintEvidence::from_frame(frame));
        }
        let discovery = self.agent_discovery.clone().or_else(|| {
            Some(AgentCachedDiscovery::from_snapshot(
                &self.discovery.snapshot(),
            ))
        });
        let paint = self.last_paint.clone();
        self.agent
            .publish_at(snapshot, discovery, paint, now_unix_ms());
    }

    fn process_agent_requests(&mut self) {
        let requests = self.agent.take_requests();
        for request in requests {
            self.respond_to_agent_request(request);
        }
    }

    fn agent_failure_payload(&mut self, kind: &AgentRequestKind, id: u64, message: &str) -> String {
        match failure_payload(kind, id, message) {
            Ok(payload) => payload,
            Err(error) => {
                self.set_status_line(format!("Agent bridge serialization failed: {error}"));
                format!(
                    "{{\"kind\":\"response\",\"id\":{id},\"result\":{{\"Err\":\"agent bridge serialization failed\"}}}}"
                )
            }
        }
    }

    fn agent_wire_payload(
        &mut self,
        message: &AgentWireMessage,
        kind: &AgentRequestKind,
        id: u64,
    ) -> String {
        match serialize_wire(message) {
            Ok(payload) => payload,
            Err(error) => {
                let message = error.to_string();
                self.agent_failure_payload(kind, id, &message)
            }
        }
    }

    fn respond_to_agent_request(&mut self, request: AgentPendingRequest) {
        let id = request.id();
        let kind = request.kind().clone();
        let payload = match kind.clone() {
            AgentRequestKind::Read { tool } => {
                let result = self.run_service_input(ServiceInput::BridgeToolCall {
                    tool: tool.tool_name().to_owned(),
                    destination: None,
                });
                match result {
                    Ok(_) => {
                        self.refresh_agent_publication();
                        let envelope = self.agent.envelope_at(now_unix_ms());
                        match envelope {
                            Some(envelope) => {
                                let message = AgentWireMessage::Response {
                                    id,
                                    result: Box::new(Ok(envelope)),
                                };
                                self.agent_wire_payload(&message, &kind, id)
                            }
                            None => self.agent_failure_payload(
                                &kind,
                                id,
                                "no capture snapshot is published yet",
                            ),
                        }
                    }
                    Err(error) => self.agent_failure_payload(&kind, id, &error.to_string()),
                }
            }
            AgentRequestKind::Command {
                command,
                destination,
            } => {
                let outcome = match self.submit_command_from_source(
                    command,
                    CommandSource::Mcp,
                    destination.as_deref(),
                ) {
                    Ok(()) => AgentCommandOutcome {
                        command: AgentCommand::from_core(command),
                        accepted: true,
                        message: "Command accepted.".to_owned(),
                    },
                    Err(error) => AgentCommandOutcome {
                        command: AgentCommand::from_core(command),
                        accepted: false,
                        message: error.to_string(),
                    },
                };
                let message = AgentWireMessage::CommandResult { id, outcome };
                self.agent_wire_payload(&message, &kind, id)
            }
        };
        request.respond(payload);
    }

    fn reconcile_pending_commands(&mut self, diagnostics: &Diagnostics) {
        let mut remaining = VecDeque::with_capacity(self.pending_commands.len());
        while let Some(pending) = self.pending_commands.pop_front() {
            let current_sequence = diagnostics.diagnostic_sequence;
            let newer = match pending.baseline_sequence {
                Some(baseline) => current_sequence > baseline,
                None => current_sequence > 0,
            };
            match pending_resolution(&pending, diagnostics, newer) {
                PendingResolution::Wait => remaining.push_back(pending),
                PendingResolution::Confirm => {
                    let ServiceResult { effects, rejection } =
                        self.service.handle(ServiceInput::ConfirmCommand {
                            generation: pending.generation,
                            sequence: pending.sequence,
                        });
                    self.apply_effects(&effects);
                    if rejection.is_some() {
                        self.internal_rejections = self.internal_rejections.saturating_add(1);
                    }
                }
                PendingResolution::Reject(reason) => {
                    let ServiceResult { effects, rejection } =
                        self.service.handle(ServiceInput::RejectCommand {
                            generation: pending.generation,
                            sequence: pending.sequence,
                            reason,
                        });
                    self.apply_effects(&effects);
                    if rejection.is_some() {
                        self.internal_rejections = self.internal_rejections.saturating_add(1);
                    }
                }
            }
        }
        self.pending_commands = remaining;
    }

    fn reconcile_snapshot(&mut self, snapshot: &SupervisorSnapshot) {
        if let Some(source) = snapshot.source {
            let ServiceResult { effects, rejection } =
                self.service.handle(ServiceInput::ObserveSource {
                    source: map_source(source),
                });
            self.apply_effects(&effects);
            if rejection.is_some() {
                self.internal_rejections = self.internal_rejections.saturating_add(1);
            }
        }
        let generation = snapshot.session_generation;
        if generation != 0 {
            if generation != self.last_session_generation {
                self.last_session_generation = generation;
                self.pending_commands.clear();
                self.replay.observe_session_generation(generation);
            }
            let lifecycle = snapshot.phase.lifecycle();
            let ServiceResult { effects, rejection } =
                self.service.handle(ServiceInput::ObserveSession {
                    generation: SessionGeneration::new(generation),
                    lifecycle,
                });
            self.apply_effects(&effects);
            if rejection.is_some() {
                self.internal_rejections = self.internal_rejections.saturating_add(1);
            }
            if lifecycle.is_terminal() {
                self.pending_commands.clear();
            }
        }
        if let Some(ready_generation) = snapshot.replay_ready_generation
            && self.replay.observe_ready(ready_generation)
        {
            self.mark_visible();
        }
        if let Some(diagnostics) = snapshot.diagnostics.as_ref() {
            let recording_active = matches!(
                diagnostics.recording.phase,
                Some(wire::RecordingPhase::Starting | wire::RecordingPhase::Recording)
            );
            if recording_active {
                let path = diagnostics.recording.path.as_deref().or(diagnostics
                    .recording
                    .raw_evidence
                    .path
                    .as_deref());
                if let Some(path) = path
                    && let Ok(destination) = RecordingDestination::new(path)
                {
                    let ServiceResult { effects, rejection } = self
                        .service
                        .handle(ServiceInput::ObserveRecordingActive { destination });
                    self.apply_effects(&effects);
                    if rejection.is_some() {
                        self.internal_rejections = self.internal_rejections.saturating_add(1);
                    }
                }
            }
            self.reconcile_pending_commands(diagnostics);
        }
        self.refresh_hardware_observation();
        match snapshot.phase {
            SupervisorPhase::Stopping => {
                self.set_status_line("Stopping capture…");
            }
            SupervisorPhase::Completed => {
                let line = match snapshot.completion_reason {
                    Some(CompletionReason::OperatorStop) => "Capture stopped.",
                    Some(CompletionReason::NaturalEnd) => "Capture completed.",
                    _ => "Capture completed.",
                };
                self.set_status_line(line);
            }
            SupervisorPhase::Error => {
                self.set_status_line(snapshot.message.clone());
            }
            SupervisorPhase::Idle | SupervisorPhase::Starting | SupervisorPhase::Running => {}
        }
    }

    fn check_pending_deadlines(&mut self, clock: f64) {
        let mut remaining = VecDeque::with_capacity(self.pending_commands.len());
        while let Some(mut pending) = self.pending_commands.pop_front() {
            let Some(deadline) = pending.deadline else {
                pending.deadline = Some(clock + COMMAND_CONFIRM_TIMEOUT_SECONDS);
                remaining.push_back(pending);
                continue;
            };
            if clock >= deadline {
                let reason = format!(
                    "{} command timed out waiting for worker confirmation.",
                    pending.command.tool_name()
                );
                let ServiceResult { effects, rejection } =
                    self.service.handle(ServiceInput::RejectCommand {
                        generation: pending.generation,
                        sequence: pending.sequence,
                        reason,
                    });
                self.apply_effects(&effects);
                if rejection.is_some() {
                    self.internal_rejections = self.internal_rejections.saturating_add(1);
                }
            } else {
                remaining.push_back(pending);
            }
        }
        self.pending_commands = remaining;
    }

    fn next_deadline(&self, clock: f64) -> Option<f64> {
        let mut next: Option<f64> = None;
        let mut consider = |deadline: f64| {
            if !deadline.is_finite() {
                return;
            }
            next = Some(match next {
                Some(current) => current.min(deadline),
                None => deadline,
            });
        };
        for pending in &self.pending_commands {
            if let Some(deadline) = pending.deadline {
                consider(deadline.max(clock));
            }
        }
        if let Some(deadline) = self.shutdown.deadline() {
            consider(deadline.max(clock));
        }
        let discovery = self.discovery.snapshot();
        if let Some(deadline) = discovery.retry_deadline_clock {
            consider(deadline.max(clock));
        }
        if let Some(active) = self.bench_preparation_active.as_ref() {
            consider(active.deadline.max(clock));
        }
        next
    }

    fn apply_settings_completion(&mut self, completion: SettingsCompletion) {
        match completion {
            SettingsCompletion::Loaded { generation, result } => {
                if self.last_settings_load_generation != Some(generation) {
                    self.stale_settings_completions =
                        self.stale_settings_completions.saturating_add(1);
                    return;
                }
                match result {
                    Ok(outcome) => {
                        let recovered = outcome.recovered_corrupt;
                        let issues = outcome.issues.len();
                        let settings = outcome.settings.clone();
                        let result = self.run_internal_with_rejection(ServiceInput::LoadSettings {
                            settings: Box::new(settings),
                            recovered_corrupt: recovered,
                        });
                        if let Some(rejection) = result {
                            self.set_settings_status(format!(
                                "Loaded settings rejected: {}",
                                Self::map_rejection(rejection)
                            ));
                        } else if recovered || issues > 0 {
                            self.set_settings_status(format!(
                                "Settings recovered with {issues} issue(s)."
                            ));
                        } else {
                            self.set_settings_status("Settings loaded.");
                        }
                    }
                    Err(error) => {
                        self.set_settings_status(format!("Could not load settings: {error}"));
                    }
                }
                self.mark_visible();
            }
            SettingsCompletion::Saved { generation, result } => {
                if self.last_settings_save_generation != Some(generation) {
                    self.stale_settings_completions =
                        self.stale_settings_completions.saturating_add(1);
                    return;
                }
                match result {
                    Ok(()) => {
                        self.set_settings_status("Settings saved.");
                    }
                    Err(error) => {
                        self.set_settings_status(format!("Could not save settings: {error}"));
                    }
                }
                self.mark_visible();
            }
        }
    }

    pub fn poll(&mut self, clock: f64, tx: &mut Tx) -> bool {
        self.clock = clock;
        if self.bench.poll_update().is_some() {
            self.refresh_hardware_observation();
            self.mark_visible();
        }
        if let Some((snapshot, revision)) = self.supervisor.refresh() {
            self.reconcile_snapshot(&snapshot);
            self.publish_agent_for_snapshot(&snapshot);
            self.last_agent_publication_revision = Some(revision);
            self.mark_visible();
        }
        for event in self.supervisor.take_replay_events() {
            if let Some(record) = self.replay.observe_event(event) {
                match record {
                    ReplayEventRecord::Progress(progress) => {
                        self.set_status_line(format!(
                            "Replay export progress: {} selected events.",
                            progress.progress.selected_events
                        ));
                    }
                    ReplayEventRecord::Result(result) => {
                        self.set_status_line(format!("Replay result: {}.", result.outcome.name()));
                    }
                }
                self.mark_visible();
            }
        }
        let snapshot_now = self.supervisor.snapshot();
        if snapshot_now.replay_events_dropped != self.last_replay_events_dropped {
            let dropped = snapshot_now
                .replay_events_dropped
                .saturating_sub(self.last_replay_events_dropped);
            self.last_replay_events_dropped = snapshot_now.replay_events_dropped;
            self.replay.note_dropped_supervisor_events(dropped);
            self.set_status_line(
                "Replay event queue overflowed; an older replay update was dropped.",
            );
            self.mark_visible();
        }
        if self.discovery.revision() != self.last_discovery_revision {
            let snapshot = self.discovery.snapshot();
            self.last_discovery_revision = snapshot.revision;
            self.sync_discovery_snapshot(&snapshot);
            self.mark_visible();
        }
        if self.discovery.take_due_auto_connect_retry(clock).is_some() {
            match self.discovery.begin_search() {
                Ok(generation) => {
                    self.set_status_line(format!(
                        "Retrying camera discovery (generation {generation})…"
                    ));
                    self.mark_visible();
                }
                Err(error) => {
                    self.set_status_line(format!("Camera discovery retry failed: {error}"));
                }
            }
        }
        if self.event_jobs.revision() != self.last_event_job_revision {
            self.last_event_job_revision = self.event_jobs.revision();
            let snapshot = self.event_jobs.snapshot();
            let line = event_job_status_line(&snapshot);
            self.set_status_line(line);
            self.mark_visible();
        }
        if self.rerun.revision() != self.last_rerun_revision {
            self.last_rerun_revision = self.rerun.revision();
            let status = self.rerun.status();
            let line = link_status_line(&status);
            self.set_status_line(line);
            self.mark_visible();
        }
        if self.voice.revision() != self.last_voice_revision {
            self.last_voice_revision = self.voice.revision();
            let snapshot = self.voice.snapshot();
            let line = format!("Voice: {}", snapshot.status.message());
            self.set_status_line(line);
            self.mark_visible();
        }
        for transcript in self.voice.drain_transcripts() {
            let ServiceResult { effects, rejection } = self
                .service
                .handle(ServiceInput::VoiceTranscript { transcript });
            self.apply_effects(&effects);
            if rejection.is_some() {
                self.internal_rejections = self.internal_rejections.saturating_add(1);
            }
        }
        for completion in self.settings_io.drain_completions() {
            self.apply_settings_completion(completion);
        }
        self.process_agent_requests();
        if !self.admission_closed
            && self.pending_commands.is_empty()
            && self.service.state_view().bridge_queue_len > 0
            && self.service.state_view().lifecycle.is_running()
        {
            self.run_internal(ServiceInput::DrainBridgeQueue);
        }
        self.try_apply_bench_configuration();
        self.sync_recording_bench_lifecycle();
        self.advance_bench_preparation(clock);
        self.check_pending_deadlines(clock);
        let _shutdown_action = self.poll_shutdown(clock);
        let current_state = self.service.state_view();
        if current_state != self.last_service_state {
            self.last_service_state = current_state;
            self.mark_visible();
        }
        if let Some(deadline) = self.next_deadline(clock) {
            tx.wake_at(deadline);
        }
        let visible = self.visible_revision != self.last_polled_visible_revision;
        self.last_polled_visible_revision = self.visible_revision;
        visible
    }

    pub fn on_key(&mut self, event: &KeyEvent, _tx: &mut Tx) -> bool {
        let is_space = matches!(&event.key, Key::Text(text) if text.as_str() == " ");
        if !is_space || event.mods.cmd || event.mods.ctrl || event.mods.alt || event.mods.logo {
            return false;
        }
        self.toggle_preview().is_ok()
    }

    #[cfg(test)]
    pub(crate) fn test_install_supervisor(&mut self) {
        self.supervisor = SupervisorController::test_handle(Arc::clone(&self.wake));
        self.last_session_generation = 0;
        self.last_agent_publication_revision = None;
    }

    #[cfg(test)]
    pub(crate) fn test_push_snapshot(&mut self, snapshot: SupervisorSnapshot) {
        self.supervisor.test_push_snapshot(snapshot);
    }

    #[cfg(test)]
    pub(crate) fn test_push_snapshot_with_diagnostics(
        &mut self,
        source: Source,
        generation: u64,
        sequence: u64,
        paused: bool,
        recording_phase: wire::RecordingPhase,
        finalized: bool,
        recording_path: Option<&str>,
    ) {
        let mut diagnostics =
            super::supervisor::diagnostics_for_test(generation, sequence, recording_phase);
        diagnostics.preview.paused = paused;
        diagnostics.recording.finalized = finalized;
        diagnostics.recording.path = recording_path.map(str::to_owned);
        let snapshot = SupervisorSnapshot {
            phase: SupervisorPhase::Running,
            message: "Running".to_owned(),
            source: Some(source),
            session_generation: generation,
            diagnostics: Some(diagnostics),
            ..Default::default()
        };
        self.supervisor.test_push_snapshot(snapshot);
    }

    #[cfg(test)]
    pub(crate) fn test_push_replay_event(&mut self, event: super::replay::ReplaySupervisorEvent) {
        self.supervisor.test_push_replay_event(event);
    }

    #[cfg(test)]
    pub(crate) fn test_take_sent(&mut self) -> Vec<Vec<u8>> {
        self.supervisor.test_take_sent()
    }

    #[cfg(test)]
    pub(crate) fn test_install_bench_links(
        &mut self,
        wavegen: Option<Box<dyn native_instruments::InstrumentLink>>,
        scope: Option<Box<dyn native_instruments::InstrumentLink>>,
    ) -> Result<(), String> {
        self.bench.install_test_links(wavegen, scope)
    }

    #[cfg(test)]
    pub(crate) fn test_bench_published_sequence(&self) -> u64 {
        self.bench.published_sequence()
    }

    #[cfg(test)]
    pub(crate) fn test_wait_bench_published_after(
        &self,
        after: u64,
        timeout: std::time::Duration,
    ) -> Result<u64, String> {
        self.bench.wait_published_after(after, timeout)
    }
}

fn bench_preset_summary(targets: BenchInstrumentTargets, preset: &BenchPreset) -> String {
    match targets {
        BenchInstrumentTargets::None => "No bench instruments".to_owned(),
        BenchInstrumentTargets::WavegenOnly => preset.wavegen.summary(),
        BenchInstrumentTargets::ScopeOnly => preset.scope.summary(),
        BenchInstrumentTargets::Both => {
            format!("{} · {}", preset.wavegen.summary(), preset.scope.summary())
        }
    }
}

fn map_source(source: Source) -> ServiceSource {
    match source {
        Source::Camera => ServiceSource::Camera,
        Source::Synthetic => ServiceSource::Synthetic,
        Source::Replay => ServiceSource::Replay,
    }
}

fn timestamp_millis(clock: f64) -> u128 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_millis(),
        Err(_) => {
            if clock.is_finite() && clock > 0.0 {
                (clock * 1000.0) as u128
            } else {
                0
            }
        }
    }
}

fn now_unix_ms() -> u64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
        Err(_) => 0,
    }
}

fn pending_resolution(
    pending: &PendingCommand,
    diagnostics: &Diagnostics,
    newer: bool,
) -> PendingResolution {
    if !newer {
        return PendingResolution::Wait;
    }
    match pending.command {
        ServiceCommand::PausePreview => {
            if diagnostics.preview.paused {
                PendingResolution::Confirm
            } else {
                PendingResolution::Wait
            }
        }
        ServiceCommand::ResumePreview => {
            if diagnostics.preview.paused {
                PendingResolution::Wait
            } else {
                PendingResolution::Confirm
            }
        }
        ServiceCommand::StartRerunStream => match diagnostics.visualization.phase {
            Some(wire::VisualizationPhase::Connecting | wire::VisualizationPhase::Connected) => {
                PendingResolution::Confirm
            }
            Some(wire::VisualizationPhase::Failed) => PendingResolution::Reject(
                diagnostics
                    .visualization
                    .error
                    .clone()
                    .unwrap_or_else(|| "worker rejected rerun stream start".to_owned()),
            ),
            _ => PendingResolution::Wait,
        },
        ServiceCommand::StopRerunStream => match diagnostics.visualization.phase {
            Some(wire::VisualizationPhase::Disabled) => PendingResolution::Confirm,
            Some(wire::VisualizationPhase::Failed) => PendingResolution::Reject(
                diagnostics
                    .visualization
                    .error
                    .clone()
                    .unwrap_or_else(|| "worker rejected rerun stream stop".to_owned()),
            ),
            _ => PendingResolution::Wait,
        },
        ServiceCommand::StartRecording => match diagnostics.recording.phase {
            Some(wire::RecordingPhase::Recording) => PendingResolution::Confirm,
            Some(wire::RecordingPhase::Failed) => PendingResolution::Reject(
                diagnostics
                    .recording
                    .error
                    .clone()
                    .unwrap_or_else(|| "worker rejected recording start".to_owned()),
            ),
            Some(wire::RecordingPhase::Idle) if diagnostics.recording.error.is_some() => {
                PendingResolution::Reject(
                    diagnostics
                        .recording
                        .error
                        .clone()
                        .unwrap_or_else(|| "worker rejected recording start".to_owned()),
                )
            }
            _ => PendingResolution::Wait,
        },
        ServiceCommand::StopRecording => match diagnostics.recording.phase {
            Some(wire::RecordingPhase::Completed | wire::RecordingPhase::Idle)
                if diagnostics.recording.finalized =>
            {
                PendingResolution::Confirm
            }
            Some(wire::RecordingPhase::Failed) => PendingResolution::Reject(
                diagnostics
                    .recording
                    .error
                    .clone()
                    .unwrap_or_else(|| "worker rejected recording stop".to_owned()),
            ),
            _ => PendingResolution::Wait,
        },
    }
}

fn event_job_status_line(snapshot: &NativeEventJobSnapshot) -> String {
    match &snapshot.status {
        NativeEventJobStatus::Idle => "Event job idle.".to_owned(),
        NativeEventJobStatus::Starting => "Starting event job…".to_owned(),
        NativeEventJobStatus::Running { stage, percent, .. } => match percent {
            Some(percent) => format!("{} ({percent}%)", stage.as_str()),
            None => stage.as_str().to_owned(),
        },
        NativeEventJobStatus::CancelRequested => "Cancelling event job…".to_owned(),
        NativeEventJobStatus::Completed { summary } => summary.clone(),
        NativeEventJobStatus::Cancelled { message } => message.clone(),
        NativeEventJobStatus::Failed { message } => message.clone(),
    }
}

fn link_status_line(status: &LinkStatus) -> String {
    match status {
        LinkStatus::Independent => "Replay playback is independent.".to_owned(),
        LinkStatus::Connecting => "Connecting replay playback control…".to_owned(),
        LinkStatus::Following { sensor_time_us } => {
            format!("Following replay playback at {sensor_time_us} µs.")
        }
        LinkStatus::Waiting(message) => format!("Playback link waiting: {message}"),
    }
}

#[cfg(test)]
mod tests {
    use self::test_support::{available_hardware, decode_command_kind};
    use super::{DEFAULT_PREVIEW_FPS, ServiceBridge, SourceLaunchRequest};
    use crate::rune_app::bridge::event_job::NativeEventJobKind;
    use crate::rune_app::bridge::replay::{
        ReplayAnalysisOperation, ReplayClipProgress, ReplayOutcome, ReplaySupervisorEvent,
        ReplaySupervisorEventKind,
    };
    use crate::rune_app::bridge::shutdown::{
        ShutdownAction, ShutdownIntent, ShutdownOutcome, ShutdownRejection,
    };
    use crate::rune_app::bridge::supervisor::{
        SupervisorPhase, SupervisorSnapshot, diagnostics_for_test,
    };
    use capture_protocol_core::wire;
    use capture_protocol_core::{CommandKind, Source};

    #[test]
    fn running_snapshot_enables_generation_fenced_commands_and_confirms_from_diagnostics()
    -> Result<(), String> {
        let mut bridge = ServiceBridge::new();
        bridge.test_install_supervisor();
        bridge
            .set_hardware_observation(available_hardware())
            .map_err(|error| error.to_string())?;
        bridge.test_push_snapshot_with_diagnostics(
            Source::Camera,
            7,
            1,
            false,
            wire::RecordingPhase::Idle,
            false,
            None,
        );
        let mut tx = rune::Tx::default();
        assert!(bridge.poll(0.0, &mut tx));
        assert!(!bridge.poll(0.1, &mut tx));
        bridge.pause_preview().map_err(|error| error.to_string())?;
        let sent = bridge.test_take_sent();
        assert_eq!(sent.len(), 1);
        let first = sent.first().ok_or("missing dispatched packet")?;
        assert_eq!(decode_command_kind(first)?, CommandKind::PausePreview);
        assert!(bridge.service_state().preview_pending);
        assert!(bridge.poll(0.2, &mut tx));
        assert!(!bridge.poll(0.25, &mut tx));
        bridge.test_push_snapshot_with_diagnostics(
            Source::Camera,
            7,
            2,
            true,
            wire::RecordingPhase::Idle,
            false,
            None,
        );
        assert!(bridge.poll(0.3, &mut tx));
        assert!(!bridge.service_state().preview_pending);
        assert_eq!(bridge.preview_paused(), Some(true));
        assert_eq!(bridge.service_state().last_sequence, 1);
        bridge.resume_preview().map_err(|error| error.to_string())?;
        let sent = bridge.test_take_sent();
        assert_eq!(
            decode_command_kind(sent.first().ok_or("missing resume packet")?)?,
            CommandKind::ResumePreview
        );
        Ok(())
    }

    #[test]
    fn stale_generation_and_sequence_rejections_never_dispatch() -> Result<(), String> {
        let mut bridge = ServiceBridge::new();
        bridge.test_install_supervisor();
        bridge
            .set_hardware_observation(available_hardware())
            .map_err(|error| error.to_string())?;
        bridge.test_push_snapshot_with_diagnostics(
            Source::Camera,
            9,
            1,
            false,
            wire::RecordingPhase::Idle,
            false,
            None,
        );
        let mut tx = rune::Tx::default();
        bridge.poll(0.0, &mut tx);
        bridge.pause_preview().map_err(|error| error.to_string())?;
        let first = bridge.test_take_sent();
        assert_eq!(first.len(), 1);
        let duplicate = bridge.pause_preview();
        assert!(duplicate.is_err());
        assert!(bridge.test_take_sent().is_empty());
        bridge.test_push_snapshot_with_diagnostics(
            Source::Camera,
            10,
            2,
            false,
            wire::RecordingPhase::Idle,
            false,
            None,
        );
        bridge.poll(0.1, &mut tx);
        assert!(!bridge.service_state().preview_pending);
        assert_eq!(bridge.service_state().session_generation.raw(), 10);
        Ok(())
    }

    #[test]
    fn pending_command_timeouts_are_explicit_deadlines_and_reject_stale_confirmations()
    -> Result<(), String> {
        let mut bridge = ServiceBridge::new();
        bridge.test_install_supervisor();
        bridge
            .set_hardware_observation(available_hardware())
            .map_err(|error| error.to_string())?;
        bridge.test_push_snapshot_with_diagnostics(
            Source::Camera,
            4,
            1,
            false,
            wire::RecordingPhase::Idle,
            false,
            None,
        );
        let mut tx = rune::Tx::default();
        bridge.poll(0.0, &mut tx);
        bridge.pause_preview().map_err(|error| error.to_string())?;
        assert!(bridge.test_take_sent().len() == 1);
        bridge.poll(1.0, &mut tx);
        assert!(bridge.service_state().preview_pending);
        assert!(bridge.poll(6.5, &mut tx));
        assert!(!bridge.service_state().preview_pending);
        bridge.test_push_snapshot_with_diagnostics(
            Source::Camera,
            4,
            2,
            true,
            wire::RecordingPhase::Idle,
            false,
            None,
        );
        bridge.poll(6.6, &mut tx);
        assert!(!bridge.service_state().preview_pending);
        assert!(bridge.service_state().last_sequence >= 1);
        Ok(())
    }

    #[test]
    fn recording_start_stop_require_newer_finalized_diagnostics() -> Result<(), String> {
        let mut bridge = ServiceBridge::new();
        bridge.test_install_supervisor();
        bridge
            .set_hardware_observation(available_hardware())
            .map_err(|error| error.to_string())?;
        bridge.test_push_snapshot_with_diagnostics(
            Source::Camera,
            12,
            1,
            false,
            wire::RecordingPhase::Idle,
            false,
            None,
        );
        let mut tx = rune::Tx::default();
        bridge.poll(0.0, &mut tx);
        bridge
            .start_recording(Some("/tmp/trial.mcap"))
            .map_err(|error| error.to_string())?;
        let sent = bridge.test_take_sent();
        let packet = sent.first().ok_or("missing recording start packet")?;
        assert_eq!(decode_command_kind(packet)?, CommandKind::StartRecording);
        assert!(bridge.service_state().recording_phase.is_pending());
        bridge.poll(0.1, &mut tx);
        assert!(bridge.service_state().recording_phase.is_pending());
        bridge.test_push_snapshot_with_diagnostics(
            Source::Camera,
            12,
            2,
            false,
            wire::RecordingPhase::Recording,
            false,
            Some("/tmp/trial.mcap"),
        );
        bridge.poll(0.2, &mut tx);
        assert!(bridge.service_state().recording_phase.is_recording());
        bridge.stop_recording().map_err(|error| error.to_string())?;
        let sent = bridge.test_take_sent();
        assert_eq!(
            decode_command_kind(sent.first().ok_or("missing stop packet")?)?,
            CommandKind::StopRecording
        );
        bridge.test_push_snapshot_with_diagnostics(
            Source::Camera,
            12,
            3,
            false,
            wire::RecordingPhase::Completed,
            false,
            Some("/tmp/trial.mcap"),
        );
        bridge.poll(0.3, &mut tx);
        assert!(bridge.service_state().recording_phase.is_pending());
        bridge.test_push_snapshot_with_diagnostics(
            Source::Camera,
            12,
            4,
            false,
            wire::RecordingPhase::Completed,
            true,
            Some("/tmp/trial.mcap"),
        );
        bridge.poll(0.4, &mut tx);
        assert!(matches!(
            bridge.service_state().recording_phase,
            app_service_core::RecordingPhase::Completed { .. }
        ));
        Ok(())
    }

    #[test]
    fn replay_ready_progress_and_results_match_supervisor_events() -> Result<(), String> {
        let mut bridge = ServiceBridge::new();
        bridge.test_install_supervisor();
        bridge
            .start_replay(
                std::path::PathBuf::from("/tmp/source.mcap"),
                super::ReplayPlaybackOptions::default(),
                DEFAULT_PREVIEW_FPS,
            )
            .map_err(|error| error.to_string())?;
        let mut tx = rune::Tx::default();
        let mut snapshot = diagnostics_for_test(21, 1, wire::RecordingPhase::Idle);
        snapshot.visualization.phase = Some(wire::VisualizationPhase::Disabled);
        let mut supervisor = SupervisorSnapshot {
            phase: SupervisorPhase::Running,
            source: Some(Source::Replay),
            session_generation: 21,
            diagnostics: Some(snapshot),
            replay_ready_generation: Some(21),
            ..Default::default()
        };
        bridge.test_push_snapshot(supervisor.clone());
        bridge.poll(0.0, &mut tx);
        assert!(bridge.replay_ready());
        let request_id = bridge
            .request_replay_analysis(ReplayAnalysisOperation::SetPlayback { playing: true })
            .map_err(|error| error.to_string())?;
        let sent = bridge.test_take_sent();
        assert!(!sent.is_empty());
        assert_eq!(bridge.replay_result(), None);
        bridge.test_push_replay_event(ReplaySupervisorEvent {
            generation: 21,
            request_id: request_id.raw(),
            kind: ReplaySupervisorEventKind::Progress(ReplayClipProgress {
                input_events: 10,
                input_triggers: 1,
                selected_events: 4,
                selected_triggers: 1,
                decoded_sensor_bytes: 20,
                output_payload_bytes: 10,
            }),
        });
        assert!(bridge.poll(0.1, &mut tx));
        assert!(bridge.replay_progress().is_some());
        bridge.test_push_replay_event(ReplaySupervisorEvent {
            generation: 21,
            request_id: request_id.raw(),
            kind: ReplaySupervisorEventKind::Result {
                outcome: ReplayOutcome::Applied,
                message: String::new(),
            },
        });
        bridge.poll(0.2, &mut tx);
        assert_eq!(
            bridge.replay_result().map(|result| result.outcome),
            Some(ReplayOutcome::Applied)
        );
        supervisor.phase = SupervisorPhase::Completed;
        bridge.test_push_snapshot(supervisor);
        bridge.poll(0.3, &mut tx);
        Ok(())
    }

    #[test]
    fn settings_apply_and_background_persistence_complete_with_generation_fencing()
    -> Result<(), String> {
        use app_service_core::{Settings, SettingsStorage, SettingsStorageError};
        use std::sync::{Arc, Mutex};

        struct TestStorage {
            contents: Arc<Mutex<Option<String>>>,
        }
        impl SettingsStorage for TestStorage {
            fn read(&self) -> Result<Option<String>, SettingsStorageError> {
                let guard = match self.contents.lock() {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                };
                Ok(guard.clone())
            }
            fn write_atomic(&self, content: &str) -> Result<(), SettingsStorageError> {
                let mut guard = match self.contents.lock() {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                };
                *guard = Some(content.to_owned());
                Ok(())
            }
        }

        let contents = Arc::new(Mutex::new(Some("accumulation_ms=90\n".to_owned())));
        let storage = Arc::new(TestStorage {
            contents: Arc::clone(&contents),
        });
        let mut bridge = ServiceBridge::with_settings(storage, Settings::default());
        let mut tx = rune::Tx::default();
        bridge
            .request_settings_load()
            .map_err(|error| error.to_string())?;
        assert!(
            bridge
                .settings_io
                .wait_for_completions(1, std::time::Duration::from_secs(2))
        );
        bridge.poll(0.0, &mut tx);
        assert_eq!(bridge.settings().accumulation_ms, 90);
        bridge
            .apply_settings(vec![app_service_core::SettingsCommand::SetAccumulationMs(
                120,
            )])
            .map_err(|error| error.to_string())?;
        assert_eq!(bridge.settings().accumulation_ms, 120);
        bridge
            .request_save_settings()
            .map_err(|error| error.to_string())?;
        assert!(
            bridge
                .settings_io
                .wait_for_completions(1, std::time::Duration::from_secs(2))
        );
        bridge.poll(0.1, &mut tx);
        assert_eq!(bridge.settings_status(), "Settings saved.");
        let guard = match contents.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        assert!(
            guard
                .as_deref()
                .is_some_and(|text| text.contains("accumulation_ms=120"))
        );
        Ok(())
    }

    #[test]
    fn event_job_and_voice_actions_update_status_visibility() -> Result<(), String> {
        let mut bridge = ServiceBridge::new();
        let mut tx = rune::Tx::default();
        let error = bridge.start_event_job(
            NativeEventJobKind::ExportArrays,
            std::path::PathBuf::from("/tmp/source.mcap"),
            None,
        );
        assert!(matches!(
            error,
            Err(crate::rune_app::bridge::error::BridgeError::EventJob(
                crate::rune_app::bridge::event_job::EventJobError::MissingDestination
            ))
        ));
        bridge
            .submit_voice_transcript("unmatched speech")
            .map_err(|error| error.to_string())?;
        assert!(bridge.status_line().contains("Voice input ignored"));
        assert!(bridge.poll(0.0, &mut tx));
        bridge.set_voice_window_active(false);
        let snapshot = bridge.voice_listener_snapshot();
        assert!(!snapshot.window_active);
        Ok(())
    }

    #[test]
    fn shutdown_fences_commands_approves_when_settled_and_rejects_expired_deadline()
    -> Result<(), String> {
        let mut bridge = ServiceBridge::new();
        bridge.test_install_supervisor();
        bridge
            .set_hardware_observation(available_hardware())
            .map_err(|error| error.to_string())?;
        bridge.test_push_snapshot_with_diagnostics(
            Source::Camera,
            3,
            1,
            false,
            wire::RecordingPhase::Idle,
            false,
            None,
        );
        let mut tx = rune::Tx::default();
        bridge.poll(0.0, &mut tx);
        assert_eq!(
            bridge.request_shutdown(ShutdownIntent::QuitApplication, 1.0),
            ShutdownAction::Wait
        );
        assert!(matches!(
            bridge.pause_preview(),
            Err(crate::rune_app::bridge::error::BridgeError::ShuttingDown { .. })
        ));
        let mut completed = bridge.supervisor_snapshot().as_ref().clone();
        completed.phase = SupervisorPhase::Completed;
        completed.message = "Stopped.".to_owned();
        bridge.test_push_snapshot(completed);
        bridge.poll(2.0, &mut tx);
        let action = bridge.poll_shutdown(2.0);
        assert_eq!(action, ShutdownAction::Approved);
        assert_eq!(bridge.shutdown_outcome(), Some(ShutdownOutcome::Approved));

        let mut expired = ServiceBridge::new();
        expired.test_install_supervisor();
        expired.test_push_snapshot_with_diagnostics(
            Source::Camera,
            4,
            1,
            false,
            wire::RecordingPhase::Idle,
            false,
            None,
        );
        let mut tx = rune::Tx::default();
        expired.poll(0.0, &mut tx);
        expired.request_shutdown(ShutdownIntent::CloseWindow, 0.0);
        let rejected = expired.poll_shutdown(10.0);
        assert_eq!(
            rejected,
            ShutdownAction::Rejected(ShutdownRejection::DeadlineExpired)
        );
        assert!(!expired.admission_closed());
        assert_eq!(expired.shutdown_outcome(), None);
        Ok(())
    }

    #[test]
    fn space_key_toggles_preview_and_ignores_unavailable_or_modified_chords() -> Result<(), String>
    {
        let mut bridge = ServiceBridge::new();
        let mut tx = rune::Tx::default();
        let space = rune::KeyEvent {
            key: rune::Key::Text(" ".to_owned()),
            mods: rune::Mods::NONE,
        };
        assert!(!bridge.on_key(&space, &mut tx));
        bridge.test_install_supervisor();
        bridge
            .set_hardware_observation(available_hardware())
            .map_err(|error| error.to_string())?;
        bridge.test_push_snapshot_with_diagnostics(
            Source::Camera,
            5,
            1,
            false,
            wire::RecordingPhase::Idle,
            false,
            None,
        );
        bridge.poll(0.0, &mut tx);
        assert!(bridge.on_key(&space, &mut tx));
        assert_eq!(bridge.test_take_sent().len(), 1);
        let mut modified = space.clone();
        modified.mods.cmd = true;
        assert!(!bridge.on_key(&modified, &mut tx));
        Ok(())
    }

    #[test]
    fn source_switch_rejects_while_recording_and_start_requires_launch() -> Result<(), String> {
        let mut bridge = ServiceBridge::new();
        bridge.test_install_supervisor();
        bridge
            .set_hardware_observation(available_hardware())
            .map_err(|error| error.to_string())?;
        bridge.test_push_snapshot_with_diagnostics(
            Source::Camera,
            6,
            1,
            false,
            wire::RecordingPhase::Recording,
            false,
            Some("/tmp/active.mcap"),
        );
        let mut tx = rune::Tx::default();
        bridge.poll(0.0, &mut tx);
        let result = bridge.start_source(SourceLaunchRequest::Camera, DEFAULT_PREVIEW_FPS);
        assert!(matches!(
            result,
            Err(crate::rune_app::bridge::error::BridgeError::SourceBusyRecording)
        ));
        Ok(())
    }

    pub(super) mod test_support {
        use capture_protocol_core::{CommandKind, CommonMessage, decode_size_prefixed};

        pub(super) fn available_hardware() -> app_service_core::HardwareObservation {
            app_service_core::HardwareObservation {
                camera: app_service_core::HardwarePresence::Available,
                piezo: app_service_core::HardwarePresence::Available,
                oscilloscope: app_service_core::HardwarePresence::Available,
                waveform_generator: app_service_core::HardwarePresence::Available,
                display: app_service_core::HardwarePresence::Available,
            }
        }

        pub(super) fn decode_command_kind(packet: &[u8]) -> Result<CommandKind, String> {
            let mut sequence = 0_u64;
            match decode_size_prefixed(packet, &mut sequence).map_err(|error| error.to_string())? {
                CommonMessage::Command(command) => Ok(command.kind),
                _ => Err("packet was not a command".to_owned()),
            }
        }
    }
}
