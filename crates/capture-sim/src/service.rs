use app_service_core::{
    AppService, AppServiceConfig, CommandRejection, CommandRequest, CommandSequence, CommandSource,
    HardwareObservation, HardwarePresence, Notice, NoticeCode, NoticeSeverity, NoticeSurface,
    NoticeTopic, PreparationStep, RecordingDestination, RecordingPhase, ServiceCommand,
    ServiceEffect, ServiceInput, ServiceRejection, ServiceResult, ServiceSource, ServiceStateView,
    SessionGeneration, SessionLifecycle, Settings, SettingsCommand, ThemeMode,
};

use crate::clock::SimDuration;
use crate::kernel::{ActorId, WakeId, WakeReason};
use crate::rng::{DetRng, RngDomain, RngStream, SimSeed};
use crate::runner::{
    MAX_RUN_OUTPUT_BYTES, ScenarioContext, SimulationCause, SimulationError, SimulationEvent,
    push_output_line,
};
use crate::scenarios::Simulation;
use crate::trace::{ServiceTraceEvent, ServiceTraceInput, ServiceTraceOutcome, TraceEventKind};

const SERVICE_ACTOR: ActorId = ActorId::new(301);
const MIN_STEP_DELAY_NS: u64 = 1_500;
const STEP_DELAY_JITTER_NS: u64 = 6_000;
const INVALIDATION_CAUSE_MASK: u32 = 0b11_1111;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ServiceVariant {
    generation_a: u64,
    hardware_fault_domain: &'static str,
    hardware_fault_presence: &'static str,
    bridge_capacity: usize,
    notice_capacity: usize,
    preparation_failure: &'static str,
    malformed_bridge_tool: &'static str,
}

impl Default for ServiceVariant {
    fn default() -> Self {
        Self {
            generation_a: 7,
            hardware_fault_domain: "camera",
            hardware_fault_presence: "absent",
            bridge_capacity: 2,
            notice_capacity: 64,
            preparation_failure: "calibrate_hot_pixels",
            malformed_bridge_tool: "unknown_tool",
        }
    }
}

pub(crate) struct ServiceSimulation {
    rng: DetRng,
    steps: Vec<ServiceInput>,
    next_step: usize,
    pending_wake: Option<WakeId>,
    wakes_scheduled: u64,
    wakes_fired: u64,
    service: AppService,
    oracle: ServiceOracle,
    variant: ServiceVariant,
    complete: bool,
    script_error: Option<SimulationError>,
}

impl ServiceSimulation {
    pub(crate) fn new(seed: SimSeed) -> Self {
        let wake_rng = RngStream::new(seed, RngDomain::Protocol, SERVICE_ACTOR, 0).generator();
        let (steps, variant, script_error) = match build_script(seed) {
            Ok((steps, variant)) => (steps, variant, None),
            Err(error) => (Vec::new(), ServiceVariant::default(), Some(error)),
        };
        let service = AppService::with_config(
            Settings::default(),
            AppServiceConfig {
                bridge_capacity: variant.bridge_capacity,
                notice_capacity: variant.notice_capacity,
                destination_revision: 1,
            },
        );
        let oracle = ServiceOracle::new(steps.len() as u64, variant);
        Self {
            rng: wake_rng,
            steps,
            next_step: 0,
            pending_wake: None,
            wakes_scheduled: 0,
            wakes_fired: 0,
            service,
            oracle,
            variant,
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
        if let Some(error) = &self.script_error {
            return Err(error.clone());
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
        push_output_line(&mut output, format_args!("capture-sim-output 1"));
        push_output_line(&mut output, format_args!("scenario=app_service"));
        push_output_line(&mut output, format_args!("steps={}", self.steps.len()));
        push_output_line(
            &mut output,
            format_args!("wakes_scheduled={}", self.wakes_scheduled),
        );
        push_output_line(
            &mut output,
            format_args!("wakes_fired={}", self.wakes_fired),
        );
        push_output_line(
            &mut output,
            format_args!("variant_generation_a={}", self.variant.generation_a),
        );
        push_output_line(
            &mut output,
            format_args!(
                "variant_hardware_fault={}-{}",
                self.variant.hardware_fault_domain, self.variant.hardware_fault_presence
            ),
        );
        push_output_line(
            &mut output,
            format_args!("variant_bridge_capacity={}", self.variant.bridge_capacity),
        );
        push_output_line(
            &mut output,
            format_args!("variant_notice_capacity={}", self.variant.notice_capacity),
        );
        push_output_line(
            &mut output,
            format_args!(
                "variant_preparation_failure={}",
                self.variant.preparation_failure
            ),
        );
        push_output_line(
            &mut output,
            format_args!(
                "variant_malformed_bridge_tool={}",
                self.variant.malformed_bridge_tool
            ),
        );
        push_output_line(
            &mut output,
            format_args!("rejected={}", self.oracle.rejected),
        );
        push_output_line(
            &mut output,
            format_args!("dispatches={}", self.oracle.dispatches),
        );
        push_output_line(
            &mut output,
            format_args!("settlements={}", self.oracle.settlements),
        );
        push_output_line(
            &mut output,
            format_args!("confirmations={}", self.oracle.confirmations),
        );
        push_output_line(
            &mut output,
            format_args!("invalidations={}", self.oracle.invalidations),
        );
        push_output_line(
            &mut output,
            format_args!(
                "invalidation_causes={}",
                self.oracle.invalidation_causes
            ),
        );
        push_output_line(
            &mut output,
            format_args!("hardware_faults={}", self.oracle.hardware_faults),
        );
        push_output_line(
            &mut output,
            format_args!("settings_rejections={}", self.oracle.settings_rejections),
        );
        push_output_line(
            &mut output,
            format_args!("stale_rejections={}", self.oracle.stale_rejections),
        );
        push_output_line(
            &mut output,
            format_args!(
                "preparation_rejections={}",
                self.oracle.preparation_rejections
            ),
        );
        push_output_line(
            &mut output,
            format_args!(
                "preparation_failures={}",
                self.oracle.preparation_failures
            ),
        );
        push_output_line(
            &mut output,
            format_args!(
                "preparation_retries={}",
                self.oracle.preparation_retries
            ),
        );
        push_output_line(
            &mut output,
            format_args!(
                "bridge_intent_rejections={}",
                self.oracle.bridge_intent_rejections
            ),
        );
        push_output_line(
            &mut output,
            format_args!(
                "bridge_full_rejections={}",
                self.oracle.bridge_full_rejections
            ),
        );
        push_output_line(
            &mut output,
            format_args!(
                "bridge_closed_rejections={}",
                self.oracle.bridge_closed_rejections
            ),
        );
        push_output_line(
            &mut output,
            format_args!("voice_ignored={}", self.oracle.voice_ignored),
        );
        push_output_line(
            &mut output,
            format_args!(
                "voice_disabled_rejections={}",
                self.oracle.voice_disabled_rejections
            ),
        );
        push_output_line(
            &mut output,
            format_args!(
                "notice_publications={}",
                self.oracle.notice_publications
            ),
        );
        push_output_line(
            &mut output,
            format_args!("notice_dedups={}", self.oracle.notice_dedups),
        );
        push_output_line(
            &mut output,
            format_args!("notice_dismissals={}", self.oracle.notice_dismissals),
        );
        push_output_line(
            &mut output,
            format_args!("notice_rejections={}", self.oracle.notice_rejections),
        );
        push_output_line(&mut output, format_args!("checks={}", self.oracle.checks));
        push_output_line(
            &mut output,
            format_args!(
                "final_session_generation={}",
                view.session_generation.raw()
            ),
        );
        push_output_line(
            &mut output,
            format_args!("final_lifecycle={}", view.lifecycle.name()),
        );
        push_output_line(
            &mut output,
            format_args!("final_source={}", view.source.name()),
        );
        push_output_line(
            &mut output,
            format_args!(
                "final_calibration_revision={}",
                view.calibration_revision
            ),
        );
        push_output_line(
            &mut output,
            format_args!("final_settings_revision={}", view.settings_revision),
        );
        push_output_line(
            &mut output,
            format_args!(
                "final_destination_revision={}",
                view.destination_revision
            ),
        );
        push_output_line(
            &mut output,
            format_args!("final_hardware_generation={}", view.hardware_generation),
        );
        push_output_line(
            &mut output,
            format_args!(
                "final_recording_phase={}",
                view.recording_phase.name()
            ),
        );
        push_output_line(
            &mut output,
            format_args!("final_frozen_some={}", view.frozen_context.is_some()),
        );
        push_output_line(
            &mut output,
            format_args!("final_bridge_closed={}", view.bridge_closed),
        );
        push_output_line(
            &mut output,
            format_args!("final_bridge_queue_len={}", view.bridge_queue_len),
        );
        push_output_line(
            &mut output,
            format_args!("final_active_notices={}", view.active_notices),
        );
        push_output_line(
            &mut output,
            format_args!(
                "active_notice_max={}",
                self.service.notices().max_active_seen()
            ),
        );
        push_output_line(
            &mut output,
            format_args!(
                "layout_neutral={}",
                self.service.notices().all_layout_neutral()
            ),
        );
        push_output_line(
            &mut output,
            format_args!(
                "voice_unmatched={}",
                self.service.voice_unmatched_count()
            ),
        );
        push_output_line(&mut output, format_args!("oracle_violations=0"));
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
    variant: ServiceVariant,
    dispatches: u64,
    settlements: u64,
    confirmations: u64,
    invalidations: u64,
    invalidation_causes: u32,
    hardware_faults: u64,
    settings_rejections: u64,
    stale_rejections: u64,
    preparation_rejections: u64,
    preparation_failures: u64,
    preparation_retries: u64,
    bridge_intent_rejections: u64,
    bridge_full_rejections: u64,
    bridge_closed_rejections: u64,
    bridge_closes: u64,
    voice_ignored: u64,
    voice_disabled_rejections: u64,
    notice_publications: u64,
    notice_dedups: u64,
    notice_dismissals: u64,
    notice_rejections: u64,
    rejected: u64,
    checks: u64,
}

impl ServiceOracle {
    fn new(expected_wakes: u64, variant: ServiceVariant) -> Self {
        Self {
            expected_wakes,
            variant,
            dispatches: 0,
            settlements: 0,
            confirmations: 0,
            invalidations: 0,
            invalidation_causes: 0,
            hardware_faults: 0,
            settings_rejections: 0,
            stale_rejections: 0,
            preparation_rejections: 0,
            preparation_failures: 0,
            preparation_retries: 0,
            bridge_intent_rejections: 0,
            bridge_full_rejections: 0,
            bridge_closed_rejections: 0,
            bridge_closes: 0,
            voice_ignored: 0,
            voice_disabled_rejections: 0,
            notice_publications: 0,
            notice_dedups: 0,
            notice_dismissals: 0,
            notice_rejections: 0,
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
        if let Some(rejection) = &result.rejection {
            self.rejected = self.rejected.saturating_add(1);
            match rejection {
                ServiceRejection::Settings(_) => {
                    self.settings_rejections = self.settings_rejections.saturating_add(1);
                }
                ServiceRejection::Command(
                    CommandRejection::HardwareBlocked(_)
                    | CommandRejection::HardwareAmbiguous(_)
                    | CommandRejection::HardwareUnknown(_),
                ) => {
                    self.hardware_faults = self.hardware_faults.saturating_add(1);
                }
                ServiceRejection::Command(
                    CommandRejection::StaleGeneration { .. }
                    | CommandRejection::StaleSequence { .. }
                    | CommandRejection::InvalidGeneration,
                )
                | ServiceRejection::StaleSession { .. }
                | ServiceRejection::StaleCalibration { .. }
                | ServiceRejection::StaleDestination { .. }
                | ServiceRejection::UnknownCompletion { .. } => {
                    self.stale_rejections = self.stale_rejections.saturating_add(1);
                }
                ServiceRejection::Preparation(_)
                | ServiceRejection::Command(
                    CommandRejection::PreparationRequired | CommandRejection::PreparationFailed,
                ) => {
                    self.preparation_rejections = self.preparation_rejections.saturating_add(1);
                }
                ServiceRejection::BridgeIntent(_) => {
                    self.bridge_intent_rejections = self.bridge_intent_rejections.saturating_add(1);
                }
                ServiceRejection::BridgeQueue(app_service_core::bridge::QueueRejection::Full) => {
                    self.bridge_full_rejections = self.bridge_full_rejections.saturating_add(1);
                }
                ServiceRejection::BridgeQueue(app_service_core::bridge::QueueRejection::Closed) => {
                    self.bridge_closed_rejections = self.bridge_closed_rejections.saturating_add(1);
                }
                ServiceRejection::VoiceDisabled => {
                    self.voice_disabled_rejections =
                        self.voice_disabled_rejections.saturating_add(1);
                }
                ServiceRejection::Notice(_) => {
                    self.notice_rejections = self.notice_rejections.saturating_add(1);
                }
                _ => {}
            }
            invariant(post.last_sequence == pre.last_sequence, 11)?;
            invariant(post.recording_phase == pre.recording_phase, 12)?;
            invariant(post.frozen_context == pre.frozen_context, 13)?;
            invariant(post.session_generation == pre.session_generation, 14)?;
            invariant(post.hardware_generation == pre.hardware_generation, 15)?;
            invariant(post.settings_revision == pre.settings_revision, 16)?;
            invariant(post.calibration_revision == pre.calibration_revision, 17)?;
            invariant(post.destination_revision == pre.destination_revision, 27)?;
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
            invariant(
                frozen.destination_revision() == post.destination_revision,
                26,
            )?;
        }
        let mut dispatched = false;
        let mut recording_started = false;
        let mut recording_stopped = false;
        let mut invalidated = false;
        let mut notices_published_this_step = 0_u32;
        let mut notices_dedup_this_step = 0_u32;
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
                    self.invalidation_causes |= 1_u32 << (cause.code().saturating_sub(1));
                }
                ServiceEffect::NoticePublished { placement, .. } => {
                    invariant(!placement.layout_shift(), 48)?;
                    notices_published_this_step += 1;
                    invariant(notices_published_this_step == 1, 77)?;
                    invariant(
                        post.active_notices == pre.active_notices.saturating_add(1),
                        49,
                    )?;
                    self.notice_publications = self.notice_publications.saturating_add(1);
                }
                ServiceEffect::NoticeDeduplicated { id } => {
                    notices_dedup_this_step += 1;
                    invariant(notices_dedup_this_step == 1, 78)?;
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
                ServiceEffect::PreparationFailed { .. } => {
                    self.preparation_failures = self.preparation_failures.saturating_add(1);
                }
                ServiceEffect::PreparationRetried => {
                    self.preparation_retries = self.preparation_retries.saturating_add(1);
                }
                ServiceEffect::VoiceIgnored { .. } => {
                    self.voice_ignored = self.voice_ignored.saturating_add(1);
                }
                ServiceEffect::BridgeClosed { dropped } => {
                    self.bridge_closes = self.bridge_closes.saturating_add(1);
                    invariant(*dropped == self.variant.bridge_capacity, 79)?;
                }
                ServiceEffect::CommandRejected { .. }
                | ServiceEffect::CommandQueued { .. }
                | ServiceEffect::BridgeSnapshotRequested
                | ServiceEffect::NoticeRejected { .. }
                | ServiceEffect::PreparationAdvanced { .. } => {}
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
        invariant(self.invalidations >= 6, 68)?;
        invariant(self.invalidation_causes == INVALIDATION_CAUSE_MASK, 80)?;
        invariant(self.hardware_faults > 0, 81)?;
        invariant(self.settings_rejections > 0, 82)?;
        invariant(self.stale_rejections > 0, 83)?;
        invariant(self.preparation_rejections > 0, 84)?;
        invariant(self.preparation_failures > 0, 85)?;
        invariant(self.preparation_retries > 0, 86)?;
        invariant(self.bridge_intent_rejections > 0, 87)?;
        invariant(self.bridge_full_rejections > 0, 88)?;
        invariant(self.bridge_closed_rejections > 0, 89)?;
        invariant(self.bridge_closes == 1, 90)?;
        invariant(self.voice_ignored > 0, 91)?;
        invariant(self.voice_disabled_rejections > 0, 92)?;
        invariant(self.notice_publications > 0, 69)?;
        invariant(self.notice_dedups > 0, 70)?;
        invariant(self.notice_dismissals > 0, 71)?;
        invariant(self.notice_rejections > 0, 93)?;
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
        ServiceInput::ObserveSession { .. } | ServiceInput::ResetSession => {
            ServiceTraceInput::Session
        }
        ServiceInput::ObserveSource { .. }
        | ServiceInput::ObserveDestination { .. }
        | ServiceInput::ObserveRecordingActive { .. } => ServiceTraceInput::Settings,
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

fn faulty_hardware(domain: &'static str, presence: HardwarePresence) -> HardwareObservation {
    let mut observation = available_hardware();
    match domain {
        "camera" => observation.camera = presence,
        "display" => observation.display = presence,
        "wavegen" => observation.waveform_generator = presence,
        _ => observation.oscilloscope = presence,
    }
    observation
}

fn presence_name(presence: HardwarePresence) -> &'static str {
    presence.name()
}

fn destination(value: &str, code: u32) -> Result<RecordingDestination, SimulationError> {
    RecordingDestination::new(value).map_err(|source| SimulationError::InvariantSource {
        code,
        source: SimulationCause::Recording(source),
    })
}

struct ScriptBuilder {
    steps: Vec<ServiceInput>,
    next_sequence: u64,
    generation: u64,
}

impl ScriptBuilder {
    fn new(generation: u64) -> Self {
        Self {
            steps: Vec::new(),
            next_sequence: 1,
            generation,
        }
    }

    fn push(&mut self, input: ServiceInput) {
        self.steps.push(input);
    }

    fn next_sequence(&self) -> u64 {
        self.next_sequence
    }

    fn take_sequence(&mut self) -> u64 {
        let sequence = self.next_sequence;
        self.next_sequence = self.next_sequence.saturating_add(1);
        sequence
    }

    fn observe_session(&mut self, generation: u64, lifecycle: SessionLifecycle) {
        if generation != self.generation {
            self.generation = generation;
            self.next_sequence = 1;
        }
        self.push(ServiceInput::ObserveSession {
            generation: SessionGeneration::new(generation),
            lifecycle,
        });
    }

    fn confirm(&mut self, generation: u64, sequence: u64) {
        self.push(ServiceInput::ConfirmCommand {
            generation: SessionGeneration::new(generation),
            sequence: CommandSequence::new(sequence),
        });
    }

    fn reject(&mut self, generation: u64, sequence: u64, reason: &str) {
        self.push(ServiceInput::RejectCommand {
            generation: SessionGeneration::new(generation),
            sequence: CommandSequence::new(sequence),
            reason: reason.to_owned(),
        });
    }

    fn admit_recording_start(&mut self, destination: RecordingDestination, accepted: bool) -> u64 {
        let sequence = self.next_sequence();
        if accepted {
            self.take_sequence();
        }
        self.push(ServiceInput::AdmitCommand {
            request: CommandRequest::RecordingStart {
                sequence: CommandSequence::new(sequence),
                generation: SessionGeneration::new(self.generation),
                source: CommandSource::Ui,
                destination,
            },
        });
        sequence
    }

    fn admit_recording_stop(&mut self, accepted: bool) -> u64 {
        let sequence = self.next_sequence();
        if accepted {
            self.take_sequence();
        }
        self.push(ServiceInput::AdmitCommand {
            request: CommandRequest::RecordingStop {
                sequence: CommandSequence::new(sequence),
                generation: SessionGeneration::new(self.generation),
                source: CommandSource::Ui,
            },
        });
        sequence
    }

    fn drain_accepted(&mut self) {
        self.push(ServiceInput::DrainBridgeQueue);
        self.take_sequence();
    }

    fn complete_preparation(&mut self) {
        self.push(ServiceInput::PreparationStep {
            step: PreparationStep::CalibrateHotPixels,
        });
        self.push(ServiceInput::PreparationStep {
            step: PreparationStep::DarkenDisplays,
        });
        self.push(ServiceInput::PreparationStep {
            step: PreparationStep::ArmBench,
        });
    }
}

fn build_script(seed: SimSeed) -> Result<(Vec<ServiceInput>, ServiceVariant), SimulationError> {
    let mut rng = RngStream::new(seed, RngDomain::Service, SERVICE_ACTOR, 0).generator();
    let generation_a = 7 + rng.below(5);
    let generation_b = generation_a + 1;
    let generation_c = generation_a + 2;
    let hardware_fault_domain = match seed.value() % 4 {
        0 => "camera",
        1 => "display",
        2 => "wavegen",
        _ => "scope",
    };
    let presence = match seed.value() % 3 {
        0 => HardwarePresence::Absent,
        1 => HardwarePresence::Ambiguous,
        _ => HardwarePresence::Unknown,
    };
    let hardware_fault_presence = presence_name(presence);
    let bridge_capacity = 1 + (seed.value() as usize % 3);
    let notice_capacity = 64 + rng.below(8) as usize;
    let preparation_failure = if seed.value() % 2 == 0 {
        "calibrate_hot_pixels"
    } else {
        "darken_displays"
    };
    let malformed_bridge_tool = match seed.value() % 4 {
        0 => "unknown_tool",
        1 => "restart_recording",
        2 => "start",
        _ => "",
    };
    let destination_suffix = seed.value() % 97;
    let destination_a = format!("sim/trial-{destination_suffix}");
    let destination_b = format!("sim/bridge-{destination_suffix}");
    let variant = ServiceVariant {
        generation_a,
        hardware_fault_domain,
        hardware_fault_presence,
        bridge_capacity,
        notice_capacity,
        preparation_failure,
        malformed_bridge_tool,
    };
    let destination_a_value = destination(&destination_a, 89)?;
    let mut builder = ScriptBuilder::new(generation_a);

    builder.observe_session(generation_a, SessionLifecycle::Running);
    builder.push(ServiceInput::ObserveSource {
        source: ServiceSource::Camera,
    });
    builder.push(ServiceInput::ObserveHardware {
        observation: available_hardware(),
    });
    builder.push(ServiceInput::ApplySettings {
        commands: vec![
            SettingsCommand::SetAutoSetupBench(true),
            SettingsCommand::SetAutoSetupHotPixelCalibration(true),
            SettingsCommand::SetDarkenBenchDisplays(true),
            SettingsCommand::SetAutoSetupWavegen(true),
            SettingsCommand::SetAutoSetupScope(true),
        ],
    });
    builder.push(ServiceInput::ObserveHardware {
        observation: faulty_hardware(hardware_fault_domain, presence),
    });
    let hardware_blocked_sequence = builder.next_sequence();
    builder.push(ServiceInput::AdmitCommand {
        request: CommandRequest::RecordingStart {
            sequence: CommandSequence::new(hardware_blocked_sequence),
            generation: SessionGeneration::new(generation_a),
            source: CommandSource::Ui,
            destination: destination_a_value.clone(),
        },
    });
    builder.push(ServiceInput::ObserveHardware {
        observation: available_hardware(),
    });
    let preparation_blocked_sequence = builder.next_sequence();
    builder.push(ServiceInput::AdmitCommand {
        request: CommandRequest::RecordingStart {
            sequence: CommandSequence::new(preparation_blocked_sequence),
            generation: SessionGeneration::new(generation_a),
            source: CommandSource::Ui,
            destination: destination_a_value.clone(),
        },
    });
    builder.push(ServiceInput::PreparationStep {
        step: PreparationStep::DarkenDisplays,
    });
    if preparation_failure == "calibrate_hot_pixels" {
        builder.push(ServiceInput::PreparationFailed {
            step: PreparationStep::CalibrateHotPixels,
            reason: "sensor busy".into(),
        });
        builder.push(ServiceInput::PreparationRetry);
        builder.complete_preparation();
    } else {
        builder.push(ServiceInput::PreparationStep {
            step: PreparationStep::CalibrateHotPixels,
        });
        builder.push(ServiceInput::PreparationFailed {
            step: PreparationStep::DarkenDisplays,
            reason: "display unreachable".into(),
        });
        builder.push(ServiceInput::PreparationRetry);
        builder.push(ServiceInput::PreparationStep {
            step: PreparationStep::DarkenDisplays,
        });
        builder.push(ServiceInput::PreparationStep {
            step: PreparationStep::ArmBench,
        });
    }

    let rejected_start = builder.admit_recording_start(destination_a_value.clone(), true);
    builder.reject(generation_a, rejected_start, "worker busy");
    let started = builder.admit_recording_start(destination_a_value.clone(), true);
    builder.confirm(generation_a, started);
    let stopped = builder.admit_recording_stop(true);
    builder.confirm(generation_a, stopped);
    builder.confirm(generation_a, stopped);

    let calibration_pending = builder.admit_recording_start(destination_a_value.clone(), true);
    builder.push(ServiceInput::ObserveCalibration { revision: 2 });
    builder.push(ServiceInput::ObserveCalibration { revision: 1 });
    builder.confirm(generation_a, calibration_pending);
    builder.complete_preparation();

    let settings_invalidated = builder.admit_recording_start(destination_a_value.clone(), true);
    builder.confirm(generation_a, settings_invalidated);
    builder.push(ServiceInput::ApplySettings {
        commands: vec![SettingsCommand::SetTheme(ThemeMode::Light)],
    });
    builder.confirm(generation_a, settings_invalidated);

    let destination_invalidated = builder.admit_recording_start(destination_a_value.clone(), true);
    builder.confirm(generation_a, destination_invalidated);
    builder.push(ServiceInput::ObserveDestination { revision: 2 });
    builder.push(ServiceInput::ObserveDestination { revision: 1 });
    builder.confirm(generation_a, destination_invalidated);

    let hardware_invalidated = builder.admit_recording_start(destination_a_value.clone(), true);
    builder.confirm(generation_a, hardware_invalidated);
    let mut piezo_changed = available_hardware();
    piezo_changed.piezo = HardwarePresence::Absent;
    builder.push(ServiceInput::ObserveHardware {
        observation: piezo_changed,
    });
    builder.confirm(generation_a, hardware_invalidated);
    builder.push(ServiceInput::ObserveHardware {
        observation: available_hardware(),
    });

    let session_invalidated = builder.admit_recording_start(destination_a_value.clone(), true);
    builder.observe_session(generation_b, SessionLifecycle::Running);
    builder.push(ServiceInput::ConfirmCommand {
        generation: SessionGeneration::new(generation_a),
        sequence: CommandSequence::new(session_invalidated),
    });
    builder.push(ServiceInput::ObserveSession {
        generation: SessionGeneration::new(generation_a),
        lifecycle: SessionLifecycle::Running,
    });
    builder.complete_preparation();

    let ended = builder.admit_recording_start(destination_a_value.clone(), true);
    builder.confirm(generation_b, ended);
    builder.observe_session(generation_b, SessionLifecycle::Completed);
    builder.push(ServiceInput::SubmitCommand {
        command: ServiceCommand::PausePreview,
        source: CommandSource::Mcp,
    });

    builder.observe_session(generation_c, SessionLifecycle::Running);
    builder.push(ServiceInput::ApplySettings {
        commands: vec![
            SettingsCommand::SetAccumulationMs(0),
            SettingsCommand::SetTheme(ThemeMode::System),
        ],
    });
    let corrupt_text = format!(
        "theme=neon\naccumulation_ms={}\nauto_connect_camera=false\nunknown_key=1\noutput_dir=\nno_equals_line\n",
        5_000 + seed.value() % 97
    );
    let corrupt = app_service_core::parse_settings(&corrupt_text);
    builder.push(ServiceInput::LoadSettings {
        settings: Box::new(corrupt.settings),
        recovered_corrupt: true,
    });
    let legacy = app_service_core::parse_settings(
        "auto_connect_camera=true\nshortcut.toggle_playback=space;k\n",
    );
    let legacy_recovered = legacy.recovered_corrupt;
    builder.push(ServiceInput::LoadSettings {
        settings: Box::new(legacy.settings),
        recovered_corrupt: legacy_recovered,
    });
    builder.push(ServiceInput::LoadSettings {
        settings: Box::new(Settings {
            accumulation_ms: 0,
            ..Settings::default()
        }),
        recovered_corrupt: false,
    });

    builder.push(ServiceInput::VoiceTranscript {
        transcript: "please start recording now".into(),
    });
    builder.push(ServiceInput::VoiceTranscript {
        transcript: "Capture, pause preview".into(),
    });
    builder.drain_accepted();
    builder.confirm(generation_c, 1);
    builder.push(ServiceInput::ApplySettings {
        commands: vec![SettingsCommand::SetVoiceCommands(false)],
    });
    builder.push(ServiceInput::VoiceTranscript {
        transcript: "stop recording".into(),
    });
    builder.push(ServiceInput::ApplySettings {
        commands: vec![SettingsCommand::SetVoiceCommands(true)],
    });
    builder.push(ServiceInput::BridgeToolCall {
        tool: malformed_bridge_tool.into(),
        destination: None,
    });
    builder.push(ServiceInput::BridgeToolCall {
        tool: "pause_preview".into(),
        destination: Some("trial".into()),
    });
    let invalid_destination = match rng.below(3) {
        0 => " ",
        1 => "a\nb",
        _ => "a\0b",
    };
    builder.push(ServiceInput::BridgeToolCall {
        tool: "start_recording".into(),
        destination: Some(invalid_destination.into()),
    });
    builder.push(ServiceInput::BridgeToolCall {
        tool: "snapshot".into(),
        destination: None,
    });
    builder.push(ServiceInput::BridgeToolCall {
        tool: "start_recording".into(),
        destination: Some(destination_b),
    });
    if bridge_capacity >= 2 {
        builder.push(ServiceInput::BridgeToolCall {
            tool: "pause_preview".into(),
            destination: None,
        });
    }
    if bridge_capacity >= 3 {
        builder.push(ServiceInput::BridgeToolCall {
            tool: "start_rerun_stream".into(),
            destination: None,
        });
    }
    builder.push(ServiceInput::BridgeToolCall {
        tool: "stop_recording".into(),
        destination: None,
    });
    let mut bridge_drain_sequences = Vec::with_capacity(bridge_capacity);
    for _ in 0..bridge_capacity {
        let sequence = builder.next_sequence();
        builder.drain_accepted();
        bridge_drain_sequences.push(sequence);
    }
    for sequence in bridge_drain_sequences {
        builder.confirm(generation_c, sequence);
    }
    builder.push(ServiceInput::BridgeToolCall {
        tool: "stop_recording".into(),
        destination: None,
    });
    let bridge_stop_sequence = builder.next_sequence();
    builder.drain_accepted();
    builder.confirm(generation_c, bridge_stop_sequence);
    for index in 0..bridge_capacity {
        let tool = match index % 3 {
            0 => "pause_preview",
            1 => "resume_preview",
            _ => "start_rerun_stream",
        };
        builder.push(ServiceInput::BridgeToolCall {
            tool: tool.into(),
            destination: None,
        });
    }
    builder.push(ServiceInput::BridgeClosed);
    builder.push(ServiceInput::BridgeToolCall {
        tool: "snapshot".into(),
        destination: None,
    });
    builder.push(ServiceInput::BridgeToolCall {
        tool: "start_rerun_stream".into(),
        destination: None,
    });
    builder.push(ServiceInput::BridgeClosed);

    let ambiguous = Notice::new(
        NoticeSeverity::Warning,
        NoticeTopic::Session,
        NoticeCode::HardwareAmbiguous,
        "Two cameras match",
    );
    builder.push(ServiceInput::PublishNotice {
        notice: ambiguous,
        surface: NoticeSurface::Toolbar,
    });
    builder.push(ServiceInput::PublishNotice {
        notice: Notice::new(
            NoticeSeverity::Failure,
            NoticeTopic::Session,
            NoticeCode::HardwareAmbiguous,
            "Two cameras match",
        )
        .with_detail("devices 1 and 2"),
        surface: NoticeSurface::Diagnostics,
    });
    builder.push(ServiceInput::DismissNotice { id: 1 });
    builder.push(ServiceInput::DismissNotice { id: 1 });
    builder.push(ServiceInput::PublishNotice {
        notice: Notice::new(
            NoticeSeverity::Progress,
            NoticeTopic::Preview,
            NoticeCode::CommandPending,
            " ",
        ),
        surface: NoticeSurface::Toolbar,
    });
    for index in 0..(notice_capacity + 8) {
        builder.push(ServiceInput::PublishNotice {
            notice: Notice::new(
                NoticeSeverity::Progress,
                NoticeTopic::Session,
                NoticeCode::CommandPending,
                format!("Flood notice {index}"),
            ),
            surface: NoticeSurface::Toolbar,
        });
    }
    Ok((builder.steps, variant))
}

#[cfg(test)]
mod tests {
    use super::{SERVICE_ACTOR, build_script, destination, input_tag};
    use crate::plan::{FaultSpec, ScenarioId, ScenarioPlan};
    use crate::rng::SimSeed;
    use crate::runner::{RunOutcome, SimulationCause, SimulationError, run_scenario};

    #[test]
    fn destination_rejection_preserves_recording_error_source() -> Result<(), String> {
        let error = match destination(" ", 89) {
            Ok(_) => return Err("blank destination must be rejected".to_owned()),
            Err(error) => error,
        };
        match error {
            SimulationError::InvariantSource {
                code: 89,
                source:
                    SimulationCause::Recording(app_service_core::RecordingError::EmptyDestination),
            } => Ok(()),
            other => Err(format!("unexpected destination error: {other:?}")),
        }
    }

    fn output_value(output: &str, key: &str) -> u64 {
        output
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{key}=")))
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or_else(|| panic!("missing numeric field {key} in output:\n{output}"))
    }

    fn output_text(output: &str, key: &str) -> String {
        output
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{key}=")))
            .map(str::to_owned)
            .unwrap_or_else(|| panic!("missing field {key} in output:\n{output}"))
    }

    #[test]
    fn app_service_scenario_replays_seed_exactly_and_preserves_invariants() {
        let plan = ScenarioPlan::default_for(ScenarioId::AppService);
        plan.validate().unwrap();
        for seed in [1_u64, 2, 3, 4, 7, 42, 99, 1024] {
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
            assert!(output.contains("final_bridge_closed=true"), "{output}");
            assert!(output.contains("final_lifecycle=running"), "{output}");
            assert_eq!(
                output_value(&output, "invalidation_causes"),
                0b11_1111,
                "{output}"
            );
            assert!(output_value(&output, "invalidations") >= 6, "{output}");
            assert!(output_value(&output, "hardware_faults") > 0, "{output}");
            assert!(output_value(&output, "settings_rejections") > 0, "{output}");
            assert!(output_value(&output, "stale_rejections") > 0, "{output}");
            assert!(
                output_value(&output, "preparation_rejections") > 0,
                "{output}"
            );
            assert!(
                output_value(&output, "preparation_failures") > 0,
                "{output}"
            );
            assert!(output_value(&output, "preparation_retries") > 0, "{output}");
            assert!(
                output_value(&output, "bridge_intent_rejections") > 0,
                "{output}"
            );
            assert!(
                output_value(&output, "bridge_full_rejections") > 0,
                "{output}"
            );
            assert!(
                output_value(&output, "bridge_closed_rejections") > 0,
                "{output}"
            );
            assert!(output_value(&output, "voice_ignored") > 0, "{output}");
            assert!(
                output_value(&output, "voice_disabled_rejections") > 0,
                "{output}"
            );
            assert!(output_value(&output, "notice_dedups") > 0, "{output}");
            assert!(output_value(&output, "notice_dismissals") > 0, "{output}");
            assert!(output_value(&output, "notice_rejections") > 0, "{output}");
            assert!(output_value(&output, "dispatches") > 0, "{output}");
            assert!(output_value(&output, "settlements") > 0, "{output}");
            assert!(output_value(&output, "confirmations") > 0, "{output}");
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
            assert!(trace.contains("outcome=voice_ignored"));
            assert!(trace.contains("outcome=preparation_failed"));
            assert!(trace.contains("outcome=bridge_closed"));
            assert!(trace.contains("wake_fired"));
        }
    }

    #[test]
    fn app_service_script_is_bounded_and_seeded() {
        let (first, first_variant) = build_script(SimSeed::new(1)).unwrap();
        let (second, second_variant) = build_script(SimSeed::new(1)).unwrap();
        let (third, third_variant) = build_script(SimSeed::new(2)).unwrap();
        assert_eq!(first, second);
        assert_eq!(first_variant, second_variant);
        assert_ne!(first, third);
        assert_ne!(first_variant, third_variant);
        assert!(first.len() > 80 && first.len() < 512);
        assert!(third.len() > 80 && third.len() < 512);
        for input in &first {
            let _ = input_tag(input);
        }
        let mut domains = std::collections::BTreeSet::new();
        let mut presences = std::collections::BTreeSet::new();
        let mut capacities = std::collections::BTreeSet::new();
        let mut failures = std::collections::BTreeSet::new();
        let mut tools = std::collections::BTreeSet::new();
        for seed in 1..=24 {
            let (_, variant) = build_script(SimSeed::new(seed)).unwrap();
            domains.insert(variant.hardware_fault_domain);
            presences.insert(variant.hardware_fault_presence);
            capacities.insert(variant.bridge_capacity);
            failures.insert(variant.preparation_failure);
            tools.insert(variant.malformed_bridge_tool);
        }
        assert_eq!(domains.len(), 4, "{domains:?}");
        assert_eq!(presences.len(), 3, "{presences:?}");
        assert_eq!(capacities.len(), 3, "{capacities:?}");
        assert_eq!(failures.len(), 2, "{failures:?}");
        assert!(tools.len() >= 3, "{tools:?}");
    }

    #[test]
    fn app_service_scenario_covers_seeded_variants_without_invariant_drift() {
        let plan = ScenarioPlan::default_for(ScenarioId::AppService);
        for seed in 1..=12 {
            let seeded = run_scenario(SimSeed::new(seed), &plan).unwrap();
            assert_eq!(
                seeded.outcome,
                RunOutcome::Passed,
                "seed {seed}: {}",
                seeded.render_report()
            );
            let output = String::from_utf8(seeded.output).unwrap();
            let expected_generation = output_value(&output, "variant_generation_a") + 2;
            assert_eq!(
                output_value(&output, "final_session_generation"),
                expected_generation
            );
            assert_eq!(
                output_value(&output, "steps") as usize,
                build_script(SimSeed::new(seed)).unwrap().0.len()
            );
            assert_eq!(output_text(&output, "final_lifecycle"), "running");
            assert_eq!(output_value(&output, "final_calibration_revision"), 2);
            assert_eq!(output_value(&output, "final_destination_revision"), 2);
            assert!(output_value(&output, "final_settings_revision") >= 5);
            assert_eq!(output_text(&output, "final_recording_phase"), "completed");
            assert_eq!(output_text(&output, "final_frozen_some"), "false");
            assert_eq!(output_value(&output, "final_bridge_queue_len"), 0);
            assert_eq!(output_text(&output, "layout_neutral"), "true");
        }
    }

    #[test]
    fn app_service_wake_faults_are_deterministic_and_typed() {
        let plan = ScenarioPlan::default_for(ScenarioId::AppService);
        let mut delayed_plan = plan.clone();
        delayed_plan.faults.push(FaultSpec::DelayWake {
            actor: SERVICE_ACTOR,
            ordinal: 1,
            delay_ns: 1_234,
        });
        let first = run_scenario(SimSeed::new(7), &delayed_plan).unwrap();
        let second = run_scenario(SimSeed::new(7), &delayed_plan).unwrap();
        assert_eq!(first.outcome, RunOutcome::Passed);
        assert_eq!(second.outcome, RunOutcome::Passed);
        assert_eq!(first.trace.bytes, second.trace.bytes);
        assert_eq!(first.output, second.output);
        let trace = String::from_utf8(first.trace.bytes).unwrap();
        assert!(trace.contains("fault_injected kind=delay_wake"));
        assert!(trace.contains("actor=301"));

        let mut stalled_plan = plan;
        stalled_plan.faults.push(FaultSpec::StallWake {
            actor: SERVICE_ACTOR,
            ordinal: 1,
        });
        let stalled_first = run_scenario(SimSeed::new(7), &stalled_plan).unwrap();
        let stalled_second = run_scenario(SimSeed::new(7), &stalled_plan).unwrap();
        assert!(!stalled_first.passed());
        assert_eq!(stalled_first.outcome, stalled_second.outcome);
        assert_eq!(stalled_first.trace.bytes, stalled_second.trace.bytes);
        let trace = String::from_utf8(stalled_first.trace.bytes).unwrap();
        assert!(trace.contains("fault_injected kind=stall_wake"));
        assert!(trace.contains("actor=301"));
    }
}
