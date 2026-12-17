use std::fmt::Write as _;

use app_service_core::{
    AppService, AppServiceConfig, CommandRequest, CommandSequence, CommandSource,
    HardwareObservation, HardwarePresence, Notice, NoticeCode, NoticeSeverity, NoticeSurface,
    NoticeTopic, PreparationStep, RecordingDestination, RecordingPhase, ServiceCommand,
    ServiceEffect, ServiceInput, ServiceResult, ServiceStateView, SessionGeneration,
    SessionLifecycle, Settings, SettingsCommand, ThemeMode,
};

use crate::clock::SimDuration;
use crate::kernel::{ActorId, WakeId, WakeReason};
use crate::rng::{DetRng, RngDomain, RngStream, SimSeed};
use crate::runner::{MAX_RUN_OUTPUT_BYTES, ScenarioContext, SimulationError, SimulationEvent};
use crate::scenarios::Simulation;
use crate::trace::{ServiceTraceEvent, ServiceTraceInput, ServiceTraceOutcome, TraceEventKind};

const SERVICE_ACTOR: ActorId = ActorId::new(301);
const MIN_STEP_DELAY_NS: u64 = 1_500;
const STEP_DELAY_JITTER_NS: u64 = 6_000;
const BRIDGE_CAPACITY: usize = 2;
const NOTICE_CAPACITY: usize = 32;
const SESSION_A: u64 = 7;
const SESSION_B: u64 = 8;

pub(crate) struct ServiceSimulation {
    rng: DetRng,
    steps: Vec<ServiceInput>,
    next_step: usize,
    pending_wake: Option<WakeId>,
    wakes_scheduled: u64,
    wakes_fired: u64,
    service: AppService,
    oracle: ServiceOracle,
    complete: bool,
    script_error: Option<u32>,
}

impl ServiceSimulation {
    pub(crate) fn new(seed: SimSeed) -> Self {
        let rng = RngStream::new(seed, RngDomain::Protocol, SERVICE_ACTOR, 0).generator();
        let (steps, script_error) = match build_script(seed) {
            Ok(steps) => (steps, None),
            Err(code) => (Vec::new(), Some(code)),
        };
        let service = AppService::with_config(
            Settings::default(),
            AppServiceConfig {
                bridge_capacity: BRIDGE_CAPACITY,
                notice_capacity: NOTICE_CAPACITY,
                destination_revision: 1,
            },
        );
        let oracle = ServiceOracle::new(steps.len() as u64);
        Self {
            rng,
            steps,
            next_step: 0,
            pending_wake: None,
            wakes_scheduled: 0,
            wakes_fired: 0,
            service,
            oracle,
            complete: false,
            script_error,
        }
    }

    fn schedule_next(&mut self, context: &mut ScenarioContext<'_>) -> Result<(), SimulationError> {
        let delay_ns = MIN_STEP_DELAY_NS + self.rng.below(STEP_DELAY_JITTER_NS + 1);
        let wake_at = context.wake_at_after(SimDuration::from_nanoseconds(delay_ns))?;
        let wake_id = context.schedule_wake(SERVICE_ACTOR, wake_at, WakeReason::ServiceStep)?;
        self.pending_wake = Some(wake_id);
        self.wakes_scheduled = self.wakes_scheduled.saturating_add(1);
        Ok(())
    }
}

impl Simulation for ServiceSimulation {
    fn start(&mut self, context: &mut ScenarioContext<'_>) -> Result<(), SimulationError> {
        if let Some(code) = self.script_error {
            return Err(SimulationError::ServiceInvariant { code });
        }
        if self.steps.is_empty() {
            self.complete = true;
            return Ok(());
        }
        self.schedule_next(context)
    }

    fn handle(
        &mut self,
        event: SimulationEvent,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        match event {
            SimulationEvent::Wake {
                wake_id,
                actor,
                reason,
                ..
            } => {
                if actor != SERVICE_ACTOR
                    || reason != WakeReason::ServiceStep
                    || self.pending_wake != Some(wake_id)
                {
                    return Err(SimulationError::UnexpectedWake { actor, reason });
                }
                self.pending_wake = None;
                self.wakes_fired = self.wakes_fired.saturating_add(1);
                let Some(input) = self.steps.get(self.next_step).cloned() else {
                    return Err(SimulationError::ServiceInvariant { code: 1 });
                };
                let step_index = self.next_step;
                self.next_step = self.next_step.saturating_add(1);
                let pre = self.service.state_view();
                let tag = input_tag(&input);
                let result = self.service.handle(input);
                let post = self.service.state_view();
                self.oracle
                    .observe_step(&result, &pre, &post, &self.service)?;
                let trace_event = summarize_step(step_index, tag, &result, &post);
                context.record_event(TraceEventKind::Service {
                    actor: SERVICE_ACTOR,
                    event: trace_event,
                })?;
                if self.next_step < self.steps.len() {
                    self.schedule_next(context)?;
                } else {
                    self.oracle.finish(
                        &self.service,
                        self.wakes_scheduled,
                        self.wakes_fired,
                        self.steps.len(),
                    )?;
                    self.complete = true;
                }
                Ok(())
            }
            SimulationEvent::Message { message_id, to, .. } => {
                Err(SimulationError::UnexpectedMessage {
                    actor: to,
                    message_id,
                })
            }
        }
    }

    fn is_complete(&self) -> bool {
        self.complete && self.pending_wake.is_none()
    }

    fn canonical_output(&self) -> Result<Vec<u8>, SimulationError> {
        let view = self.service.state_view();
        let mut output = String::new();
        let _ = writeln!(output, "capture-sim-output 1");
        let _ = writeln!(output, "scenario=app_service");
        let _ = writeln!(output, "steps={}", self.steps.len());
        let _ = writeln!(output, "wakes_scheduled={}", self.wakes_scheduled);
        let _ = writeln!(output, "wakes_fired={}", self.wakes_fired);
        let _ = writeln!(output, "rejected={}", self.oracle.rejected);
        let _ = writeln!(output, "dispatches={}", self.oracle.dispatches);
        let _ = writeln!(output, "settlements={}", self.oracle.settlements);
        let _ = writeln!(output, "confirmations={}", self.oracle.confirmations);
        let _ = writeln!(output, "invalidations={}", self.oracle.invalidations);
        let _ = writeln!(
            output,
            "notice_publications={}",
            self.oracle.notice_publications
        );
        let _ = writeln!(output, "notice_dedups={}", self.oracle.notice_dedups);
        let _ = writeln!(
            output,
            "notice_dismissals={}",
            self.oracle.notice_dismissals
        );
        let _ = writeln!(output, "checks={}", self.oracle.checks);
        let _ = writeln!(
            output,
            "final_session_generation={}",
            view.session_generation.raw()
        );
        let _ = writeln!(output, "final_lifecycle={}", view.lifecycle.name());
        let _ = writeln!(
            output,
            "final_calibration_revision={}",
            view.calibration_revision
        );
        let _ = writeln!(output, "final_settings_revision={}", view.settings_revision);
        let _ = writeln!(
            output,
            "final_hardware_generation={}",
            view.hardware_generation
        );
        let _ = writeln!(
            output,
            "final_recording_phase={}",
            view.recording_phase.name()
        );
        let _ = writeln!(output, "final_bridge_closed={}", view.bridge_closed);
        let _ = writeln!(output, "final_bridge_queue_len={}", view.bridge_queue_len);
        let _ = writeln!(output, "final_active_notices={}", view.active_notices);
        let _ = writeln!(
            output,
            "active_notice_max={}",
            self.service.notices().max_active_seen()
        );
        let _ = writeln!(
            output,
            "layout_neutral={}",
            self.service.notices().all_layout_neutral()
        );
        let _ = writeln!(
            output,
            "voice_unmatched={}",
            self.service.voice_unmatched_count()
        );
        let _ = writeln!(output, "oracle_violations=0");
        let bytes = output.into_bytes();
        if bytes.len() > MAX_RUN_OUTPUT_BYTES {
            return Err(SimulationError::OutputTooLarge {
                bytes: bytes.len(),
                limit: MAX_RUN_OUTPUT_BYTES,
            });
        }
        Ok(bytes)
    }
}

fn invariant(condition: bool, code: u32) -> Result<(), SimulationError> {
    if condition {
        Ok(())
    } else {
        Err(SimulationError::ServiceInvariant { code })
    }
}

struct ServiceOracle {
    expected_wakes: u64,
    dispatches: u64,
    settlements: u64,
    confirmations: u64,
    invalidations: u64,
    notice_publications: u64,
    notice_dedups: u64,
    notice_dismissals: u64,
    rejected: u64,
    checks: u64,
}

impl ServiceOracle {
    fn new(expected_wakes: u64) -> Self {
        Self {
            expected_wakes,
            dispatches: 0,
            settlements: 0,
            confirmations: 0,
            invalidations: 0,
            notice_publications: 0,
            notice_dedups: 0,
            notice_dismissals: 0,
            rejected: 0,
            checks: 0,
        }
    }

    fn observe_step(
        &mut self,
        result: &ServiceResult,
        pre: &ServiceStateView,
        post: &ServiceStateView,
        service: &AppService,
    ) -> Result<(), SimulationError> {
        self.checks = self.checks.saturating_add(1);
        invariant(service.notices().all_layout_neutral(), 10)?;
        if result.rejection.is_some() {
            self.rejected = self.rejected.saturating_add(1);
            invariant(post.last_sequence == pre.last_sequence, 11)?;
            invariant(post.recording_phase == pre.recording_phase, 12)?;
            invariant(post.frozen_context == pre.frozen_context, 13)?;
            invariant(post.session_generation == pre.session_generation, 14)?;
            invariant(post.hardware_generation == pre.hardware_generation, 15)?;
            invariant(post.settings_revision == pre.settings_revision, 16)?;
            invariant(post.calibration_revision == pre.calibration_revision, 17)?;
        } else if post.session_generation != pre.session_generation {
            invariant(post.last_sequence == 0, 18)?;
            invariant(
                post.session_generation.raw() > pre.session_generation.raw(),
                19,
            )?;
        } else {
            invariant(post.last_sequence >= pre.last_sequence, 20)?;
        }
        if post.recording_phase.is_active() {
            invariant(post.frozen_context.is_some(), 21)?;
        } else {
            invariant(post.frozen_context.is_none(), 22)?;
        }
        if let Some(frozen) = post.frozen_context {
            invariant(frozen.session_generation() == post.session_generation, 23)?;
            invariant(
                frozen.calibration_revision() == post.calibration_revision,
                24,
            )?;
            invariant(frozen.settings_revision() == post.settings_revision, 25)?;
            invariant(frozen.destination_revision() == 1, 26)?;
        }
        let mut dispatched = false;
        let mut recording_started = false;
        let mut recording_stopped = false;
        let mut invalidated = false;
        for effect in &result.effects {
            match effect {
                ServiceEffect::Dispatch { sequence, .. } => {
                    dispatched = true;
                    invariant(sequence.raw() == pre.last_sequence.saturating_add(1), 30)?;
                    invariant(post.last_sequence == sequence.raw(), 31)?;
                }
                ServiceEffect::CommandSettled { .. } => {
                    invariant(pre.preview_pending || pre.rerun_pending, 33)?;
                    self.settlements = self.settlements.saturating_add(1);
                }
                ServiceEffect::RecordingStarted {
                    destination,
                    frozen,
                } => {
                    recording_started = true;
                    invariant(pre.recording_phase.is_pending(), 34)?;
                    invariant(pre.frozen_context == Some(*frozen), 35)?;
                    invariant(post.frozen_context == Some(*frozen), 36)?;
                    invariant(frozen.session_generation() == post.session_generation, 37)?;
                    invariant(
                        frozen.calibration_revision() == post.calibration_revision,
                        38,
                    )?;
                    invariant(frozen.settings_revision() == post.settings_revision, 39)?;
                    invariant(
                        matches!(
                            &post.recording_phase,
                            RecordingPhase::Recording { destination: current } if current == destination
                        ),
                        40,
                    )?;
                    self.confirmations = self.confirmations.saturating_add(1);
                }
                ServiceEffect::RecordingStopped { destination } => {
                    recording_stopped = true;
                    invariant(
                        matches!(
                            &pre.recording_phase,
                            RecordingPhase::Stopping { destination: current } if current == destination
                        ),
                        41,
                    )?;
                    invariant(post.frozen_context.is_none(), 42)?;
                    invariant(
                        matches!(
                            &post.recording_phase,
                            RecordingPhase::Completed { destination: current } if current == destination
                        ),
                        43,
                    )?;
                    self.confirmations = self.confirmations.saturating_add(1);
                }
                ServiceEffect::ContextInvalidated { cause, .. } => {
                    invalidated = true;
                    invariant(pre.frozen_context.is_some(), 44)?;
                    invariant(post.frozen_context.is_none(), 45)?;
                    invariant(!post.recording_phase.is_active(), 46)?;
                    invariant(
                        matches!(
                            &post.recording_phase,
                            RecordingPhase::Failed(failure) if failure.cause() == Some(*cause)
                        ),
                        47,
                    )?;
                    self.invalidations = self.invalidations.saturating_add(1);
                }
                ServiceEffect::NoticePublished { placement, .. } => {
                    invariant(!placement.layout_shift(), 48)?;
                    invariant(
                        post.active_notices == pre.active_notices.saturating_add(1),
                        49,
                    )?;
                    self.notice_publications = self.notice_publications.saturating_add(1);
                }
                ServiceEffect::NoticeDeduplicated { id } => {
                    invariant(post.active_notices == pre.active_notices, 50)?;
                    invariant(service.notices().record(*id).is_some(), 51)?;
                    self.notice_dedups = self.notice_dedups.saturating_add(1);
                }
                ServiceEffect::NoticeDismissed { .. } => {
                    invariant(
                        post.active_notices.saturating_add(1) == pre.active_notices,
                        52,
                    )?;
                    self.notice_dismissals = self.notice_dismissals.saturating_add(1);
                }
                ServiceEffect::HardwareReconcile { plan } => {
                    invariant(plan.generation > pre.hardware_generation, 53)?;
                    invariant(post.hardware_generation == plan.generation, 54)?;
                }
                ServiceEffect::SettingsChanged { revision } => {
                    invariant(*revision > pre.settings_revision, 55)?;
                    invariant(post.settings_revision == *revision, 56)?;
                }
                ServiceEffect::CommandRejected { .. }
                | ServiceEffect::CommandQueued { .. }
                | ServiceEffect::BridgeClosed { .. }
                | ServiceEffect::BridgeSnapshotRequested
                | ServiceEffect::VoiceIgnored { .. }
                | ServiceEffect::NoticeRejected { .. }
                | ServiceEffect::PreparationAdvanced { .. }
                | ServiceEffect::PreparationFailed { .. }
                | ServiceEffect::PreparationRetried => {}
            }
        }
        if dispatched {
            self.dispatches = self.dispatches.saturating_add(1);
        }
        if invalidated {
            invariant(!recording_started && !recording_stopped, 57)?;
        }
        Ok(())
    }

    fn finish(
        &self,
        service: &AppService,
        wakes_scheduled: u64,
        wakes_fired: u64,
        step_count: usize,
    ) -> Result<(), SimulationError> {
        invariant(self.expected_wakes == step_count as u64, 60)?;
        invariant(wakes_scheduled == self.expected_wakes, 61)?;
        invariant(wakes_fired == self.expected_wakes, 62)?;
        invariant(self.expected_wakes > 0, 63)?;
        invariant(self.checks == self.expected_wakes, 64)?;
        invariant(self.dispatches > 0, 65)?;
        invariant(self.settlements > 0, 66)?;
        invariant(self.confirmations > 0, 67)?;
        invariant(self.invalidations >= 2, 68)?;
        invariant(self.notice_publications > 0, 69)?;
        invariant(self.notice_dedups > 0, 70)?;
        invariant(self.notice_dismissals > 0, 71)?;
        invariant(self.rejected > 0, 72)?;
        invariant(service.notices().all_layout_neutral(), 73)?;
        invariant(
            service.notices().total_deduplicated() == self.notice_dedups,
            74,
        )?;
        invariant(
            service.notices().total_published() == self.notice_publications,
            75,
        )?;
        invariant(
            service.notices().total_dismissed() == self.notice_dismissals,
            76,
        )?;
        Ok(())
    }
}

fn input_tag(input: &ServiceInput) -> ServiceTraceInput {
    match input {
        ServiceInput::ObserveSession { .. } => ServiceTraceInput::Session,
        ServiceInput::ObserveCalibration { .. } => ServiceTraceInput::Calibration,
        ServiceInput::ObserveHardware { .. } => ServiceTraceInput::Hardware,
        ServiceInput::ApplySettings { .. } | ServiceInput::LoadSettings { .. } => {
            ServiceTraceInput::Settings
        }
        ServiceInput::AdmitCommand { .. } => ServiceTraceInput::Command,
        ServiceInput::SubmitCommand { .. } => ServiceTraceInput::Submit,
        ServiceInput::BridgeToolCall { .. } => ServiceTraceInput::BridgeCall,
        ServiceInput::VoiceTranscript { .. } => ServiceTraceInput::Voice,
        ServiceInput::DrainBridgeQueue => ServiceTraceInput::Drain,
        ServiceInput::ConfirmCommand { .. } => ServiceTraceInput::Confirm,
        ServiceInput::RejectCommand { .. } => ServiceTraceInput::Reject,
        ServiceInput::PreparationStep { .. } => ServiceTraceInput::Preparation,
        ServiceInput::PreparationFailed { .. } => ServiceTraceInput::PreparationFailure,
        ServiceInput::PreparationRetry => ServiceTraceInput::PreparationRetry,
        ServiceInput::PublishNotice { .. } => ServiceTraceInput::NoticePublish,
        ServiceInput::DismissNotice { .. } => ServiceTraceInput::NoticeDismiss,
        ServiceInput::BridgeClosed => ServiceTraceInput::BridgeClosed,
    }
}

fn summarize_step(
    step_index: usize,
    input: ServiceTraceInput,
    result: &ServiceResult,
    post: &ServiceStateView,
) -> ServiceTraceEvent {
    let (outcome, detail) = if let Some(rejection) = &result.rejection {
        (ServiceTraceOutcome::Rejected, rejection.code())
    } else {
        let mut outcome = ServiceTraceOutcome::NoChange;
        let mut detail = 0_u32;
        if let Some(effect) = result.effects.first() {
            match effect {
                ServiceEffect::ContextInvalidated { cause, .. } => {
                    outcome = ServiceTraceOutcome::ContextInvalidated;
                    detail = cause.code();
                }
                ServiceEffect::RecordingStarted { .. } => {
                    outcome = ServiceTraceOutcome::RecordingStarted;
                    detail = 0;
                }
                ServiceEffect::RecordingStopped { .. } => {
                    outcome = ServiceTraceOutcome::RecordingStopped;
                    detail = 0;
                }
                ServiceEffect::Dispatch { command, .. } => {
                    outcome = ServiceTraceOutcome::Dispatched;
                    detail = command.code();
                }
                ServiceEffect::CommandSettled { command, .. } => {
                    outcome = ServiceTraceOutcome::Settled;
                    detail = command.code();
                }
                ServiceEffect::CommandRejected { command, .. } => {
                    outcome = ServiceTraceOutcome::CommandRejected;
                    detail = command.code();
                }
                ServiceEffect::CommandQueued { command, .. } => {
                    outcome = ServiceTraceOutcome::Queued;
                    detail = command.code();
                }
                ServiceEffect::BridgeSnapshotRequested => {
                    outcome = ServiceTraceOutcome::BridgeSnapshot;
                    detail = 0;
                }
                ServiceEffect::BridgeClosed { dropped } => {
                    outcome = ServiceTraceOutcome::BridgeClosed;
                    detail = *dropped as u32;
                }
                ServiceEffect::VoiceIgnored { displayed } => {
                    outcome = ServiceTraceOutcome::VoiceIgnored;
                    detail = displayed.chars().count() as u32;
                }
                ServiceEffect::NoticePublished { id, .. } => {
                    outcome = ServiceTraceOutcome::NoticePublished;
                    detail = *id as u32;
                }
                ServiceEffect::NoticeDeduplicated { id } => {
                    outcome = ServiceTraceOutcome::NoticeDeduplicated;
                    detail = *id as u32;
                }
                ServiceEffect::NoticeDismissed { id } => {
                    outcome = ServiceTraceOutcome::NoticeDismissed;
                    detail = *id as u32;
                }
                ServiceEffect::HardwareReconcile { plan } => {
                    outcome = ServiceTraceOutcome::HardwareReconciled;
                    detail = plan.generation as u32;
                }
                ServiceEffect::SettingsChanged { revision } => {
                    outcome = ServiceTraceOutcome::SettingsChanged;
                    detail = *revision as u32;
                }
                ServiceEffect::PreparationAdvanced { step, ready } => {
                    outcome = ServiceTraceOutcome::PreparationAdvanced;
                    detail = step.code() + if *ready { 10 } else { 0 };
                }
                ServiceEffect::PreparationFailed { step } => {
                    outcome = ServiceTraceOutcome::PreparationFailed;
                    detail = step.code();
                }
                ServiceEffect::PreparationRetried => {
                    outcome = ServiceTraceOutcome::PreparationRetried;
                    detail = 0;
                }
                ServiceEffect::NoticeRejected { code } => {
                    outcome = ServiceTraceOutcome::Rejected;
                    detail = *code;
                }
            }
        }
        (outcome, detail)
    };
    ServiceTraceEvent {
        step: step_index as u32,
        input,
        outcome,
        detail,
        sequence: post.last_sequence,
        generation: post.session_generation.raw(),
    }
}

fn available_hardware() -> HardwareObservation {
    HardwareObservation {
        camera: HardwarePresence::Available,
        piezo: HardwarePresence::Available,
        oscilloscope: HardwarePresence::Available,
        waveform_generator: HardwarePresence::Available,
        display: HardwarePresence::Available,
    }
}

fn command_request(
    sequence: u64,
    generation: u64,
    source: CommandSource,
    command: ServiceCommand,
) -> Result<CommandRequest, u32> {
    let sequence = CommandSequence::new(sequence);
    let generation = SessionGeneration::new(generation);
    match command {
        ServiceCommand::PausePreview => Ok(CommandRequest::Preview {
            sequence,
            generation,
            source,
            paused: true,
        }),
        ServiceCommand::ResumePreview => Ok(CommandRequest::Preview {
            sequence,
            generation,
            source,
            paused: false,
        }),
        ServiceCommand::StartRerunStream => Ok(CommandRequest::Rerun {
            sequence,
            generation,
            source,
            enable: true,
        }),
        ServiceCommand::StopRerunStream => Ok(CommandRequest::Rerun {
            sequence,
            generation,
            source,
            enable: false,
        }),
        ServiceCommand::StartRecording => Err(88),
        ServiceCommand::StopRecording => Ok(CommandRequest::RecordingStop {
            sequence,
            generation,
            source,
        }),
    }
}

fn build_script(seed: SimSeed) -> Result<Vec<ServiceInput>, u32> {
    let destination = RecordingDestination::new(format!("sim/trial-{}", seed.value() % 11))
        .ok()
        .ok_or(89_u32)?;
    let preview_first = command_request(
        1,
        SESSION_A,
        CommandSource::Ui,
        ServiceCommand::PausePreview,
    )
    .ok()
    .ok_or(90_u32)?;
    let duplicate_preview = command_request(
        2,
        SESSION_A,
        CommandSource::Ui,
        ServiceCommand::ResumePreview,
    )
    .ok()
    .ok_or(91_u32)?;
    let stale_sequence_preview = command_request(
        1,
        SESSION_A,
        CommandSource::Ui,
        ServiceCommand::ResumePreview,
    )
    .ok()
    .ok_or(92_u32)?;
    let recording_start = |sequence: u64, generation: u64| ServiceInput::AdmitCommand {
        request: CommandRequest::RecordingStart {
            sequence: CommandSequence::new(sequence),
            generation: SessionGeneration::new(generation),
            source: CommandSource::Ui,
            destination: destination.clone(),
        },
    };
    let recording_stop = |sequence: u64| ServiceInput::AdmitCommand {
        request: CommandRequest::RecordingStop {
            sequence: CommandSequence::new(sequence),
            generation: SessionGeneration::new(SESSION_A),
            source: CommandSource::Ui,
        },
    };
    let steps = vec![
        ServiceInput::ObserveSession {
            generation: SessionGeneration::new(SESSION_A),
            lifecycle: SessionLifecycle::Running,
        },
        ServiceInput::ObserveHardware {
            observation: available_hardware(),
        },
        ServiceInput::AdmitCommand {
            request: preview_first,
        },
        ServiceInput::AdmitCommand {
            request: duplicate_preview,
        },
        ServiceInput::ConfirmCommand {
            generation: SessionGeneration::new(6),
            sequence: CommandSequence::new(1),
        },
        ServiceInput::ConfirmCommand {
            generation: SessionGeneration::new(SESSION_A),
            sequence: CommandSequence::new(1),
        },
        ServiceInput::AdmitCommand {
            request: stale_sequence_preview,
        },
        recording_start(2, SESSION_A),
        ServiceInput::ConfirmCommand {
            generation: SessionGeneration::new(SESSION_A),
            sequence: CommandSequence::new(2),
        },
        recording_stop(3),
        ServiceInput::RejectCommand {
            generation: SessionGeneration::new(SESSION_A),
            sequence: CommandSequence::new(3),
            reason: "worker busy".into(),
        },
        recording_stop(4),
        ServiceInput::ConfirmCommand {
            generation: SessionGeneration::new(SESSION_A),
            sequence: CommandSequence::new(4),
        },
        ServiceInput::ObserveCalibration { revision: 3 },
        ServiceInput::ObserveCalibration { revision: 2 },
        ServiceInput::ObserveCalibration { revision: 3 },
        ServiceInput::ApplySettings {
            commands: vec![
                SettingsCommand::SetAccumulationMs(0),
                SettingsCommand::SetTheme(ThemeMode::Light),
            ],
        },
        ServiceInput::ApplySettings {
            commands: vec![
                SettingsCommand::SetAutoSetupBench(true),
                SettingsCommand::SetAutoSetupHotPixelCalibration(true),
                SettingsCommand::SetDarkenBenchDisplays(true),
                SettingsCommand::SetAutoSetupWavegen(true),
                SettingsCommand::SetAutoSetupScope(true),
            ],
        },
        ServiceInput::PreparationStep {
            step: PreparationStep::DarkenDisplays,
        },
        ServiceInput::PreparationStep {
            step: PreparationStep::CalibrateHotPixels,
        },
        ServiceInput::PreparationFailed {
            step: PreparationStep::DarkenDisplays,
            reason: "display unreachable".into(),
        },
        recording_start(5, SESSION_A),
        ServiceInput::PreparationRetry,
        ServiceInput::PreparationStep {
            step: PreparationStep::DarkenDisplays,
        },
        ServiceInput::PreparationStep {
            step: PreparationStep::ArmBench,
        },
        recording_start(5, SESSION_A),
        ServiceInput::ConfirmCommand {
            generation: SessionGeneration::new(SESSION_A),
            sequence: CommandSequence::new(5),
        },
        ServiceInput::ObserveCalibration { revision: 4 },
        ServiceInput::ConfirmCommand {
            generation: SessionGeneration::new(SESSION_A),
            sequence: CommandSequence::new(5),
        },
        recording_start(6, SESSION_A),
        ServiceInput::ObserveSession {
            generation: SessionGeneration::new(6),
            lifecycle: SessionLifecycle::Running,
        },
        ServiceInput::ObserveSession {
            generation: SessionGeneration::new(SESSION_B),
            lifecycle: SessionLifecycle::Running,
        },
        ServiceInput::PreparationStep {
            step: PreparationStep::CalibrateHotPixels,
        },
        ServiceInput::PreparationStep {
            step: PreparationStep::DarkenDisplays,
        },
        ServiceInput::PreparationStep {
            step: PreparationStep::ArmBench,
        },
        ServiceInput::VoiceTranscript {
            transcript: "please start recording now".into(),
        },
        ServiceInput::VoiceTranscript {
            transcript: "Capture, start recording!".into(),
        },
        ServiceInput::DrainBridgeQueue,
        ServiceInput::BridgeToolCall {
            tool: "snapshot".into(),
            destination: None,
        },
        ServiceInput::BridgeToolCall {
            tool: "pause_preview".into(),
            destination: None,
        },
        ServiceInput::BridgeToolCall {
            tool: "resume_preview".into(),
            destination: None,
        },
        ServiceInput::BridgeToolCall {
            tool: "stop_rerun_stream".into(),
            destination: None,
        },
        ServiceInput::DrainBridgeQueue,
        ServiceInput::BridgeClosed,
        ServiceInput::BridgeToolCall {
            tool: "snapshot".into(),
            destination: None,
        },
        ServiceInput::BridgeToolCall {
            tool: "start_rerun_stream".into(),
            destination: None,
        },
        ServiceInput::VoiceTranscript {
            transcript: "stop recording".into(),
        },
        ServiceInput::DrainBridgeQueue,
        ServiceInput::ApplySettings {
            commands: vec![SettingsCommand::SetVoiceCommands(false)],
        },
        ServiceInput::LoadSettings {
            settings: Box::new(Settings::default()),
            recovered_corrupt: true,
        },
        ServiceInput::PublishNotice {
            notice: Notice::new(
                NoticeSeverity::Warning,
                NoticeTopic::Session,
                NoticeCode::HardwareAmbiguous,
                "Two cameras match",
            ),
            surface: NoticeSurface::Toolbar,
        },
        ServiceInput::PublishNotice {
            notice: Notice::new(
                NoticeSeverity::Failure,
                NoticeTopic::Session,
                NoticeCode::HardwareAmbiguous,
                "Two cameras match",
            )
            .with_detail("devices 1 and 2"),
            surface: NoticeSurface::Diagnostics,
        },
        ServiceInput::DismissNotice { id: 1 },
        ServiceInput::PublishNotice {
            notice: Notice::new(
                NoticeSeverity::Progress,
                NoticeTopic::Preview,
                NoticeCode::CommandPending,
                " ",
            ),
            surface: NoticeSurface::Toolbar,
        },
    ];
    Ok(steps)
}

#[cfg(test)]
mod tests {
    use super::{build_script, input_tag};
    use crate::plan::{ScenarioId, ScenarioPlan};
    use crate::rng::SimSeed;
    use crate::runner::{RunOutcome, run_scenario};

    #[test]
    fn app_service_scenario_replays_seed_exactly_and_preserves_invariants() {
        let plan = ScenarioPlan::default_for(ScenarioId::AppService);
        plan.validate().unwrap();
        for seed in [1_u64, 2, 3, 4] {
            let first = run_scenario(SimSeed::new(seed), &plan).expect("first run");
            let second = run_scenario(SimSeed::new(seed), &plan).expect("second run");
            assert_eq!(
                first.outcome,
                RunOutcome::Passed,
                "seed {seed}: {}",
                first.render_report()
            );
            assert_eq!(second.outcome, RunOutcome::Passed);
            assert_eq!(first.trace.bytes, second.trace.bytes);
            assert_eq!(first.trace.hash, second.trace.hash);
            assert_eq!(first.output, second.output);
            assert_eq!(first.output_hash, second.output_hash);
            let output = String::from_utf8(first.output.clone()).expect("utf8 output");
            assert!(output.contains("scenario=app_service"), "{output}");
            assert!(output.contains("oracle_violations=0"), "{output}");
            assert!(output.contains("layout_neutral=true"), "{output}");
            assert!(output.contains("final_session_generation=8"), "{output}");
            assert!(output.contains("final_bridge_closed=true"), "{output}");
            assert!(output.contains("invalidations=2"), "{output}");
            assert!(!output.contains("dispatches=0"), "{output}");
            assert!(!output.contains("notice_dedups=0"), "{output}");
            let trace = String::from_utf8(first.trace.bytes.clone()).expect("utf8 trace");
            assert!(
                trace
                    .contains("service actor=301 step=0 input=session outcome=hardware_reconciled")
            );
            assert!(trace.contains("outcome=dispatched"));
            assert!(trace.contains("outcome=rejected"));
            assert!(trace.contains("outcome=recording_started"));
            assert!(trace.contains("outcome=recording_stopped"));
            assert!(trace.contains("outcome=context_invalidated"));
            assert!(trace.contains("outcome=notice_deduplicated"));
            assert!(trace.contains("wake_fired"));
        }
    }

    #[test]
    fn app_service_script_is_bounded_and_seeded() {
        let first = build_script(SimSeed::new(1)).unwrap();
        let second = build_script(SimSeed::new(1)).unwrap();
        let third = build_script(SimSeed::new(2)).unwrap();
        assert_eq!(first.len(), 54);
        assert_eq!(first.len(), second.len());
        assert_eq!(first, second);
        assert_eq!(first.len(), third.len());
        assert_ne!(first, third);
        for input in &first {
            let _ = input_tag(input);
        }
    }
}
