use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::clock::SimDuration;
use crate::kernel::{ActorId, MessageId, WakeId, WakeReason};
use crate::plan::{FaultSpec, FaultTarget, ScenarioId, StorageFault};
use crate::rng::{DetRng, RngDomain, RngStream, SimSeed};
use crate::runner::{MAX_RUN_OUTPUT_BYTES, ScenarioContext, SimulationError, SimulationEvent};
use crate::storage::{
    AppendOpen, ClipLimits, ClipMode, ClipRequest, DerivedMcapReservation, ExportDirectory,
    FaultOutcome, FaultPlan, FaultRule, FaultTrigger, FinalizationError, FinalizationErrorKind,
    FinalizationExpectation, FinalizationOracle, FinalizationProtocol, FinalizationStage,
    FinalizationViolation, IoErrorClass, McapChannel, McapRecording, PiezoSample,
    PiezoSpoolWriter, RawEvt3Recording, RecordingMarker, RecordingMarkerState, RrdArtifactWriter,
    RrdOpen, RrdReservation, SettingsDocument, SettingsStore, StagedRrdPublication,
    StorageAccounting, StorageError, StorageInvariantViolation, StorageLimits, StorageLimitsError,
    StorageResource, TruncateOpen, Vfs, VfsOperation, VfsPath, clip_temporary_path,
    encode_mcap_artifact, export_clip, quarantine_artifact, read_piezo_spool, recording_marker_paths,
    validate_mcap_path, validate_raw_path, validate_replay_index_path, validate_rrd_path,
    write_replay_index, write_rrd_artifact,
};
use crate::supervisor::{SupervisorFault, SupervisorMachine, SupervisorReport, SupervisorSpec};
use crate::trace::{
    RequestRejection, ResponseRejection, StorageTraceEvent, StorageTraceOutcome,
    StorageTracePhase, SupervisorTraceEvent, TraceEventKind,
};

const CLIENT: ActorId = ActorId::new(1);
const SERVER: ActorId = ActorId::new(2);
const GENERATION: u64 = 1;
const TOTAL_REQUESTS: u64 = 4;
const MAX_REFERENCE_PAYLOAD_BYTES: u64 = 64;
const CLIENT_INTERVAL_MIN_NS: u64 = 60;
const CLIENT_INTERVAL_JITTER_NS: u64 = 300;
const RESPONSE_MIN_NS: u64 = 40;
const RESPONSE_JITTER_NS: u64 = 120;
const REQUEST_TIMEOUT_NS: u64 = 2_000;

pub trait Simulation {
    fn start(&mut self, context: &mut ScenarioContext<'_>) -> Result<(), SimulationError>;

    fn handle(
        &mut self,
        event: SimulationEvent,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError>;

    fn is_complete(&self) -> bool;

    fn canonical_output(&self) -> Result<Vec<u8>, SimulationError>;
}

pub fn create_simulation(scenario: ScenarioId, seed: SimSeed) -> Box<dyn Simulation> {
    match scenario {
        ScenarioId::ProtocolPipeline => Box::new(ProtocolPipelineSimulation::new(seed)),
        ScenarioId::AppService => Box::new(crate::service::ServiceSimulation::new(seed)),
        ScenarioId::ReplayWorker => Box::new(crate::replay::ReplaySimulation::new(seed)),
        ScenarioId::AcquisitionRecording => {
            Box::new(crate::acquisition::AcquisitionSimulation::new(seed))
        }
        ScenarioId::SupervisorProcess => Box::new(SupervisorProcessSimulation::new(seed)),
        ScenarioId::StorageLifecycle => Box::new(StorageSimulation::new(seed)),
    }
}

struct CompletedRequest {
    sequence: u64,
    payload_bytes: u64,
    attempts: u32,
}

struct OutstandingRequest {
    sequence: u64,
    payload_bytes: u64,
    attempt: u32,
    timeout_wake: Option<WakeId>,
}

struct ClientState {
    next_sequence: u64,
    completed: Vec<CompletedRequest>,
    outstanding: Option<OutstandingRequest>,
    duplicate_rejections: u64,
    unknown_rejections: u64,
    rng: DetRng,
}

struct ServerPending {
    sequence: u64,
    generation: u64,
    payload_bytes: u64,
}

struct ServerState {
    last_accepted: u64,
    pending: BTreeMap<WakeId, ServerPending>,
    rejected_requests: u64,
    rng: DetRng,
}

struct ProtocolPipelineSimulation {
    client: ClientState,
    server: ServerState,
    complete: bool,
}

impl ProtocolPipelineSimulation {
    fn new(seed: SimSeed) -> Self {
        let client_rng = RngStream::new(seed, RngDomain::Protocol, CLIENT, 0).generator();
        let server_rng = RngStream::new(seed, RngDomain::Protocol, SERVER, 0).generator();
        Self {
            client: ClientState {
                next_sequence: 1,
                completed: Vec::new(),
                outstanding: None,
                duplicate_rejections: 0,
                unknown_rejections: 0,
                rng: client_rng,
            },
            server: ServerState {
                last_accepted: 0,
                pending: BTreeMap::new(),
                rejected_requests: 0,
                rng: server_rng,
            },
            complete: false,
        }
    }

    fn client_interval(&mut self) -> SimDuration {
        SimDuration::from_nanoseconds(
            CLIENT_INTERVAL_MIN_NS + self.client.rng.below(CLIENT_INTERVAL_JITTER_NS + 1),
        )
    }

    fn server_response_delay(&mut self) -> SimDuration {
        SimDuration::from_nanoseconds(
            RESPONSE_MIN_NS + self.server.rng.below(RESPONSE_JITTER_NS + 1),
        )
    }

    fn handle_client_send(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        if self.client.outstanding.is_some() {
            return Err(SimulationError::UnexpectedWake {
                actor: CLIENT,
                reason: WakeReason::ClientSend,
            });
        }
        let sequence = self.client.next_sequence;
        self.client.next_sequence = sequence.saturating_add(1);
        let payload_bytes = 1 + self.client.rng.below(MAX_REFERENCE_PAYLOAD_BYTES);
        context.record_event(TraceEventKind::RequestIssued {
            actor: CLIENT,
            sequence,
            payload_bytes,
        })?;
        context.send_message(CLIENT, SERVER, sequence, GENERATION, payload_bytes)?;
        let timeout_at =
            context.wake_at_after(SimDuration::from_nanoseconds(REQUEST_TIMEOUT_NS))?;
        let timeout_wake = context.schedule_wake(CLIENT, timeout_at, WakeReason::ClientTimeout)?;
        self.client.outstanding = Some(OutstandingRequest {
            sequence,
            payload_bytes,
            attempt: 1,
            timeout_wake: Some(timeout_wake),
        });
        Ok(())
    }

    fn handle_client_timeout(
        &mut self,
        wake_id: WakeId,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let (sequence, payload_bytes, attempt) = {
            let Some(outstanding) = self.client.outstanding.as_mut() else {
                return Err(SimulationError::UnexpectedWake {
                    actor: CLIENT,
                    reason: WakeReason::ClientTimeout,
                });
            };
            if outstanding.timeout_wake != Some(wake_id) {
                return Err(SimulationError::UnexpectedWake {
                    actor: CLIENT,
                    reason: WakeReason::ClientTimeout,
                });
            }
            outstanding.timeout_wake = None;
            outstanding.attempt = outstanding.attempt.saturating_add(1);
            (
                outstanding.sequence,
                outstanding.payload_bytes,
                outstanding.attempt,
            )
        };
        context.record_event(TraceEventKind::RequestRetried {
            actor: CLIENT,
            sequence,
            attempt,
        })?;
        context.send_message(CLIENT, SERVER, sequence, GENERATION, payload_bytes)?;
        let timeout_at =
            context.wake_at_after(SimDuration::from_nanoseconds(REQUEST_TIMEOUT_NS))?;
        let timeout_wake = context.schedule_wake(CLIENT, timeout_at, WakeReason::ClientTimeout)?;
        if let Some(outstanding) = self.client.outstanding.as_mut() {
            outstanding.timeout_wake = Some(timeout_wake);
        }
        Ok(())
    }

    fn schedule_server_response(
        &mut self,
        sequence: u64,
        generation: u64,
        payload_bytes: u64,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let delay = self.server_response_delay();
        let wake_at = context.wake_at_after(delay)?;
        let wake_id = context.schedule_wake(SERVER, wake_at, WakeReason::ServerRespond)?;
        self.server.pending.insert(
            wake_id,
            ServerPending {
                sequence,
                generation,
                payload_bytes,
            },
        );
        Ok(())
    }

    fn handle_server_message(
        &mut self,
        sequence: u64,
        generation: u64,
        payload_bytes: u64,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        if generation != GENERATION {
            self.server.rejected_requests = self.server.rejected_requests.saturating_add(1);
            context.record_event(TraceEventKind::RequestRejected {
                actor: SERVER,
                sequence,
                rejection: RequestRejection::GenerationMismatch,
            })?;
            return Ok(());
        }
        let next_expected = self.server.last_accepted.saturating_add(1);
        if sequence == next_expected {
            self.server.last_accepted = sequence;
            context.record_event(TraceEventKind::RequestAccepted {
                actor: SERVER,
                sequence,
                payload_bytes,
            })?;
            self.schedule_server_response(sequence, generation, payload_bytes, context)?;
        } else if self.server.last_accepted != 0 && sequence == self.server.last_accepted {
            self.schedule_server_response(sequence, generation, payload_bytes, context)?;
        } else {
            self.server.rejected_requests = self.server.rejected_requests.saturating_add(1);
            context.record_event(TraceEventKind::RequestRejected {
                actor: SERVER,
                sequence,
                rejection: RequestRejection::UnexpectedSequence,
            })?;
        }
        Ok(())
    }

    fn handle_server_response(
        &mut self,
        wake_id: WakeId,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let Some(pending) = self.server.pending.remove(&wake_id) else {
            return Err(SimulationError::UnexpectedWake {
                actor: SERVER,
                reason: WakeReason::ServerRespond,
            });
        };
        context.send_message(
            SERVER,
            CLIENT,
            pending.sequence,
            pending.generation,
            pending.payload_bytes,
        )?;
        Ok(())
    }

    fn handle_client_message(
        &mut self,
        message_id: MessageId,
        sequence: u64,
        generation: u64,
        payload_bytes: u64,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let matches_outstanding = self.client.outstanding.as_ref().is_some_and(|outstanding| {
            generation == GENERATION
                && outstanding.sequence == sequence
                && outstanding.payload_bytes == payload_bytes
        });
        if matches_outstanding {
            let Some(outstanding) = self.client.outstanding.take() else {
                return Err(SimulationError::UnexpectedMessage {
                    actor: CLIENT,
                    message_id,
                });
            };
            if let Some(timeout_wake) = outstanding.timeout_wake {
                let _ = context.cancel_wake(timeout_wake)?;
            }
            context.record_event(TraceEventKind::ResponseAccepted {
                actor: CLIENT,
                sequence,
                payload_bytes,
            })?;
            self.client.completed.push(CompletedRequest {
                sequence,
                payload_bytes,
                attempts: outstanding.attempt,
            });
            if self.client.completed.len() as u64 >= TOTAL_REQUESTS {
                self.complete = true;
            } else {
                let delay = self.client_interval();
                let wake_at = context.wake_at_after(delay)?;
                context.schedule_wake(CLIENT, wake_at, WakeReason::ClientSend)?;
            }
        } else {
            let duplicate = self
                .client
                .completed
                .iter()
                .any(|completed| completed.sequence == sequence);
            let rejection = if duplicate {
                self.client.duplicate_rejections =
                    self.client.duplicate_rejections.saturating_add(1);
                ResponseRejection::DuplicateResponse
            } else {
                self.client.unknown_rejections = self.client.unknown_rejections.saturating_add(1);
                ResponseRejection::UnknownSequence
            };
            context.record_event(TraceEventKind::ResponseRejected {
                actor: CLIENT,
                sequence,
                rejection,
            })?;
        }
        Ok(())
    }
}

impl Simulation for ProtocolPipelineSimulation {
    fn start(&mut self, context: &mut ScenarioContext<'_>) -> Result<(), SimulationError> {
        let delay = self.client_interval();
        let wake_at = context.wake_at_after(delay)?;
        context.schedule_wake(CLIENT, wake_at, WakeReason::ClientSend)?;
        Ok(())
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
            } => match (actor, reason) {
                (CLIENT, WakeReason::ClientSend) => self.handle_client_send(context),
                (CLIENT, WakeReason::ClientTimeout) => self.handle_client_timeout(wake_id, context),
                (SERVER, WakeReason::ServerRespond) => {
                    self.handle_server_response(wake_id, context)
                }
                (actor, reason) => Err(SimulationError::UnexpectedWake { actor, reason }),
            },
            SimulationEvent::Message {
                message_id,
                from,
                to,
                sequence,
                generation,
                payload_bytes,
            } => match (to, from) {
                (SERVER, CLIENT) => {
                    self.handle_server_message(sequence, generation, payload_bytes, context)
                }
                (CLIENT, SERVER) => self.handle_client_message(
                    message_id,
                    sequence,
                    generation,
                    payload_bytes,
                    context,
                ),
                _ => Err(SimulationError::UnexpectedMessage {
                    actor: to,
                    message_id,
                }),
            },
        }
    }

    fn is_complete(&self) -> bool {
        self.complete && self.server.pending.is_empty() && self.client.outstanding.is_none()
    }

    fn canonical_output(&self) -> Result<Vec<u8>, SimulationError> {
        let mut output = String::new();
        let _ = writeln!(output, "capture-sim-output 1");
        let _ = writeln!(output, "scenario=protocol_pipeline");
        let _ = writeln!(output, "completed={}", self.client.completed.len());
        for completed in &self.client.completed {
            let _ = writeln!(
                output,
                "request sequence={} payload_bytes={} attempts={}",
                completed.sequence, completed.payload_bytes, completed.attempts
            );
        }
        let _ = writeln!(
            output,
            "client_duplicate_rejections={}",
            self.client.duplicate_rejections
        );
        let _ = writeln!(
            output,
            "client_unknown_rejections={}",
            self.client.unknown_rejections
        );
        let _ = writeln!(
            output,
            "server_rejections={}",
            self.server.rejected_requests
        );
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

const SUPERVISOR_SCENARIO_ACTOR: ActorId = ActorId::new(601);

pub(crate) struct SupervisorProcessSimulation {
    seed: SimSeed,
    machine: Option<SupervisorMachine>,
    pending_wake: Option<WakeId>,
    report: Option<SupervisorReport>,
    faults_applied: u64,
    complete: bool,
}

impl SupervisorProcessSimulation {
    pub(crate) fn new(seed: SimSeed) -> Self {
        Self {
            seed,
            machine: None,
            pending_wake: None,
            report: None,
            faults_applied: 0,
            complete: false,
        }
    }

    fn schedule_next(&mut self, context: &mut ScenarioContext<'_>) -> Result<(), SimulationError> {
        let deadline = self
            .machine
            .as_ref()
            .and_then(SupervisorMachine::next_wake_deadline_ns);
        let Some(deadline_ns) = deadline else {
            return self.finish_machine(context);
        };
        let now_ns = context.now().nanoseconds();
        let delay_ns = deadline_ns.saturating_sub(now_ns);
        let wake_at = context.wake_at_after(SimDuration::from_nanoseconds(delay_ns))?;
        let wake_id = context.schedule_wake(
            SUPERVISOR_SCENARIO_ACTOR,
            wake_at,
            WakeReason::SupervisorStep,
        )?;
        self.pending_wake = Some(wake_id);
        Ok(())
    }

    fn finish_machine(&mut self, context: &mut ScenarioContext<'_>) -> Result<(), SimulationError> {
        let Some(machine) = self.machine.take() else {
            return Ok(());
        };
        let report = machine.finish();
        if let Err(error) = report.verify() {
            return Err(SimulationError::SupervisorOracle { error });
        }
        Self::emit_report(context, &report)?;
        self.report = Some(report);
        self.complete = true;
        Ok(())
    }

    fn emit_report(
        context: &mut ScenarioContext<'_>,
        report: &SupervisorReport,
    ) -> Result<(), SimulationError> {
        let delivered = report
            .commands
            .iter()
            .filter(|command| matches!(command.result, Some(Ok(()))))
            .count() as u64;
        let failed = report
            .commands
            .iter()
            .filter(|command| matches!(command.result, Some(Err(_))))
            .count() as u64;
        let events = [
            SupervisorTraceEvent::Spec {
                seed: report.seed.value(),
                fault: report.fault,
            },
            SupervisorTraceEvent::Outcome {
                outcome: report.outcome,
                steps: report.steps,
                virtual_time_ns: report.virtual_time_ns,
            },
            SupervisorTraceEvent::Commands {
                count: report.commands.len() as u64,
                delivered,
                failed,
            },
            SupervisorTraceEvent::Cleanup {
                stages: report.cleanup_stages.len() as u64,
                effects: report.cleanup_effects.len() as u64,
                escalations: report.cleanup_escalations,
                poisoned: report.poisoned,
            },
            SupervisorTraceEvent::Process {
                reaped: report.process_reaped as u64,
            },
            SupervisorTraceEvent::Protocol {
                failures: report.protocol_failures,
                stale_rejections: report.stale_rejections,
                duplicate_rejections: report.duplicate_rejections,
                session_errors: report.session_errors.len() as u64,
            },
            SupervisorTraceEvent::Wakes {
                signals: report.wake_signals,
                takes: report.wake_takes,
                notifications: report.notifications,
            },
            SupervisorTraceEvent::Output {
                stdout_peak_bytes: report.stdout_peak_bytes as u64,
                stdout_rejected_bytes: report.stdout_rejected_bytes,
                stderr_bytes: report.stderr_bytes as u64,
                stderr_dropped: report.stderr_dropped,
            },
            SupervisorTraceEvent::SlowConsumer {
                latched: report.slow_consumer_latched,
            },
            SupervisorTraceEvent::SessionErrors {
                count: report.session_errors.len() as u64,
            },
            SupervisorTraceEvent::Verified { verified: true },
        ];
        for event in events {
            context.record_event(TraceEventKind::Supervisor {
                actor: SUPERVISOR_SCENARIO_ACTOR,
                event,
            })?;
        }
        Ok(())
    }
}

impl Simulation for SupervisorProcessSimulation {
    fn start(&mut self, context: &mut ScenarioContext<'_>) -> Result<(), SimulationError> {
        let fault = match context.take_fault(FaultTarget::Supervisor)? {
            Some(FaultSpec::Supervisor { fault }) => {
                self.faults_applied = self.faults_applied.saturating_add(1);
                fault
            }
            Some(_) => return Err(SimulationError::InvalidFault { index: 0 }),
            None => SupervisorFault::Baseline,
        };
        let spec = SupervisorSpec::new(self.seed.value(), fault);
        let machine = match SupervisorMachine::prepare(spec) {
            Ok(machine) => machine,
            Err(error) => return Err(SimulationError::SupervisorOracle { error }),
        };
        let complete_immediately =
            machine.is_complete() || machine.next_wake_deadline_ns().is_none();
        self.machine = Some(machine);
        if complete_immediately {
            self.finish_machine(context)
        } else {
            self.schedule_next(context)
        }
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
                if actor != SUPERVISOR_SCENARIO_ACTOR
                    || reason != WakeReason::SupervisorStep
                    || self.pending_wake != Some(wake_id)
                {
                    return Err(SimulationError::UnexpectedWake { actor, reason });
                }
                self.pending_wake = None;
                let progressed = match self.machine.as_mut() {
                    Some(machine) => match machine.step_one() {
                        Ok(progressed) => progressed,
                        Err(error) => return Err(SimulationError::SupervisorOracle { error }),
                    },
                    None => return Err(SimulationError::Invariant { code: 4 }),
                };
                if !progressed {
                    return self.finish_machine(context);
                }
                let next_deadline = self.machine.as_ref().and_then(|machine| {
                    if machine.is_complete() {
                        None
                    } else {
                        machine.next_wake_deadline_ns()
                    }
                });
                match next_deadline {
                    Some(_) => self.schedule_next(context),
                    None => self.finish_machine(context),
                }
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
        self.complete
    }

    fn canonical_output(&self) -> Result<Vec<u8>, SimulationError> {
        let Some(report) = self.report.as_ref() else {
            return Err(SimulationError::Invariant { code: 2 });
        };
        let mut output = String::new();
        let _ = writeln!(output, "capture-sim-output 1");
        let _ = writeln!(output, "scenario=supervisor_process");
        let _ = writeln!(output, "seed={}", report.seed.value());
        let _ = writeln!(output, "fault={}", report.fault.name());
        let _ = writeln!(output, "faults_applied={}", self.faults_applied);
        let _ = writeln!(output, "outcome={}", report.outcome.name());
        let _ = writeln!(output, "report_steps={}", report.steps);
        let _ = writeln!(output, "virtual_time_ns={}", report.virtual_time_ns);
        let _ = writeln!(output, "protocol_failures={}", report.protocol_failures);
        let _ = writeln!(output, "stale_rejections={}", report.stale_rejections);
        let _ = writeln!(
            output,
            "duplicate_rejections={}",
            report.duplicate_rejections
        );
        let _ = writeln!(output, "wake_signals={}", report.wake_signals);
        let _ = writeln!(output, "wake_takes={}", report.wake_takes);
        let _ = writeln!(output, "notifications={}", report.notifications);
        let _ = writeln!(output, "stdout_peak_bytes={}", report.stdout_peak_bytes);
        let _ = writeln!(
            output,
            "stdout_rejected_bytes={}",
            report.stdout_rejected_bytes
        );
        let _ = writeln!(output, "stderr_bytes={}", report.stderr_bytes);
        let _ = writeln!(output, "stderr_dropped={}", report.stderr_dropped);
        let _ = writeln!(output, "process_reaped={}", report.process_reaped);
        let _ = writeln!(output, "poisoned={}", report.poisoned);
        let _ = writeln!(
            output,
            "slow_consumer_latched={}",
            report.slow_consumer_latched
        );
        let _ = writeln!(output, "cleanup_escalations={}", report.cleanup_escalations);
        let stages = report
            .cleanup_stages
            .iter()
            .map(|stage| stage.label())
            .collect::<Vec<_>>()
            .join(",");
        let _ = writeln!(output, "cleanup_stages={stages}");
        let _ = writeln!(
            output,
            "cleanup_effects={}",
            report.cleanup_effects.join(",")
        );
        let _ = writeln!(output, "commands={}", report.commands.len());
        for command in &report.commands {
            let label = match command.result {
                Some(Ok(())) => "ok",
                Some(Err(error)) => error.name(),
                None => "unresolved",
            };
            let _ = writeln!(
                output,
                "command sequence={} kind={} result={label}",
                command.sequence,
                command.kind.label()
            );
        }
        let _ = writeln!(output, "session_errors={}", report.session_errors.len());
        for error in &report.session_errors {
            let _ = writeln!(output, "session_error={error}");
        }
        let _ = writeln!(output, "report_trace_hash={}", report.trace_hash);
        let _ = writeln!(output, "report_output_hash={}", report.output_hash);
        let _ = writeln!(output, "report_trace_entries={}", report.trace.len());
        for entry in &report.trace {
            let _ = writeln!(output, "report_trace={entry}");
        }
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

const STORAGE_ACTOR: ActorId = ActorId::new(701);
const STORAGE_STEP_BASE_NS: u64 = 4_000;
const STORAGE_STEP_JITTER_NS: u64 = 4_000;
const KNOWN_GOOD: &[u8] = b"known-good";
const STORAGE_PHASES: [StorageTracePhase; 16] = [
    StorageTracePhase::Prepare,
    StorageTracePhase::RawEvt3,
    StorageTracePhase::McapRecording,
    StorageTracePhase::DerivedMcap,
    StorageTracePhase::NativeRrd,
    StorageTracePhase::StagedRrd,
    StorageTracePhase::ExportDirectory,
    StorageTracePhase::PiezoSpool,
    StorageTracePhase::Settings,
    StorageTracePhase::ReplayIndex,
    StorageTracePhase::ClipExport,
    StorageTracePhase::Quarantine,
    StorageTracePhase::CrashRecovery,
    StorageTracePhase::StorageFault,
    StorageTracePhase::Accounting,
    StorageTracePhase::Finalize,
];

fn storage_limits() -> StorageLimits {
    StorageLimits::new(1_000_000, 500_000, 256, 64)
}

fn storage_path(input: &str) -> Result<VfsPath, SimulationError> {
    match VfsPath::parse(input) {
        Ok(path) => Ok(path),
        Err(_) => Err(SimulationError::Invariant { code: 1_101 }),
    }
}

fn storage_failure(failure: StorageError) -> SimulationError {
    SimulationError::StorageFailure { failure }
}

fn finalization_failure(failure: FinalizationError) -> SimulationError {
    SimulationError::FinalizationFailure { failure }
}

fn finalization_violation(violation: FinalizationViolation) -> SimulationError {
    SimulationError::FinalizationViolation { violation }
}

fn storage_invariant(violation: StorageInvariantViolation) -> SimulationError {
    SimulationError::StorageInvariant { violation }
}

fn storage_limits_failure(failure: StorageLimitsError) -> SimulationError {
    SimulationError::StorageLimits { failure }
}

fn storage_check(condition: bool, code: u32) -> Result<(), SimulationError> {
    if condition {
        Ok(())
    } else {
        Err(SimulationError::Invariant { code })
    }
}

fn storage_fault_plan(rules: Vec<FaultRule>) -> Result<FaultPlan, SimulationError> {
    match FaultPlan::new(rules) {
        Ok(plan) => Ok(plan),
        Err(_) => Err(SimulationError::Invariant { code: 1_102 }),
    }
}

fn storage_rule(
    operation: VfsOperation,
    path: Option<VfsPath>,
    outcome: FaultOutcome,
) -> FaultRule {
    FaultRule {
        trigger: FaultTrigger::Operation {
            operation,
            path,
            occurrence: 1,
        },
        outcome,
    }
}

fn write_durable_file(
    vfs: &mut Vfs,
    path: &VfsPath,
    bytes: &[u8],
) -> Result<(), SimulationError> {
    let handle = vfs.create_new_file(path).map_err(storage_failure)?;
    vfs.write_all(handle, bytes).map_err(storage_failure)?;
    vfs.flush(handle).map_err(storage_failure)?;
    vfs.sync_file(handle).map_err(storage_failure)?;
    vfs.close(handle).map_err(storage_failure)?;
    Ok(())
}

fn verify_expectation(
    vfs: &Vfs,
    expectation: &FinalizationExpectation,
) -> Result<StorageAccounting, SimulationError> {
    FinalizationOracle::verify(vfs, expectation).map_err(finalization_violation)
}

fn storage_event(
    context: &mut ScenarioContext<'_>,
    event: StorageTraceEvent,
) -> Result<(), SimulationError> {
    context.record_event(TraceEventKind::Storage {
        actor: STORAGE_ACTOR,
        event,
    })
}

fn record_storage_phase(
    context: &mut ScenarioContext<'_>,
    phase: StorageTracePhase,
    outcome: StorageTraceOutcome,
    bytes: u64,
    entries: u64,
) -> Result<(), SimulationError> {
    storage_event(
        context,
        StorageTraceEvent::Phase {
            phase,
            outcome,
            bytes,
            entries,
        },
    )
}

fn append_mutation(vfs: &mut Vfs, source: &VfsPath) -> Result<(), FinalizationError> {
    let handle = vfs
        .open_append_file(source, AppendOpen::Existing)
        .map_err(|error| FinalizationError::storage(FinalizationStage::WriteArtifact, error))?;
    vfs.write_all(handle, b"mutation")
        .map_err(|error| FinalizationError::storage(FinalizationStage::WriteArtifact, error))?;
    vfs.flush(handle)
        .map_err(|error| FinalizationError::storage(FinalizationStage::FlushArtifact, error))?;
    vfs.sync_file(handle)
        .map_err(|error| FinalizationError::storage(FinalizationStage::SyncArtifact, error))?;
    vfs.close(handle)
        .map_err(|error| FinalizationError::storage(FinalizationStage::CloseArtifact, error))?;
    Ok(())
}

fn run_storage_fault(fault: StorageFault) -> Result<u64, SimulationError> {
    match fault {
        StorageFault::NoSpace => {
            let mut vfs = Vfs::new(StorageLimits::new(16, 8, 8, 4))
                .map_err(storage_limits_failure)?;
            let full = storage_path("full.bin")?;
            let digits: &[u8] = b"12345678";
            write_durable_file(&mut vfs, &full, digits)?;
            let second = storage_path("second.bin")?;
            let handle = vfs.create_new_file(&second).map_err(storage_failure)?;
            let no_space = vfs.write_all(handle, b"123456789");
            storage_check(
                matches!(
                    &no_space,
                    Err(StorageError::NoSpace {
                        resource: StorageResource::FileBytes,
                        ..
                    })
                ),
                1_201,
            )?;
            vfs.close(handle).map_err(storage_failure)?;
            vfs.sync_dir(&VfsPath::root()).map_err(storage_failure)?;
            let accounting = vfs.verify_invariants().map_err(storage_invariant)?;
            storage_check(
                accounting.total_file_bytes == 8 && accounting.open_handles == 0,
                1_202,
            )?;
            storage_check(
                vfs.file_bytes(&full).map_err(storage_failure)? == digits,
                1_203,
            )?;
            Ok(8)
        }
        StorageFault::IoError => {
            let io_path = storage_path("io.bin")?;
            let plan = storage_fault_plan(vec![storage_rule(
                VfsOperation::Write,
                Some(io_path.clone()),
                FaultOutcome::IoError {
                    class: IoErrorClass::Uncategorized,
                },
            )])?;
            let mut vfs = Vfs::with_faults(storage_limits(), plan)
                .map_err(storage_limits_failure)?;
            let keep = storage_path("keep.bin")?;
            write_durable_file(&mut vfs, &keep, KNOWN_GOOD)?;
            vfs.sync_dir(&VfsPath::root()).map_err(storage_failure)?;
            let handle = vfs.create_new_file(&io_path).map_err(storage_failure)?;
            let error = vfs.write_all(handle, b"abc");
            storage_check(
                matches!(
                    &error,
                    Err(StorageError::Io {
                        operation: VfsOperation::Write,
                        class: IoErrorClass::Uncategorized,
                        ..
                    })
                ),
                1_211,
            )?;
            let metadata = vfs.metadata(&io_path).map_err(storage_failure)?;
            storage_check(metadata.size_bytes == 0, 1_212)?;
            vfs.close(handle).map_err(storage_failure)?;
            let accounting = vfs.verify_invariants().map_err(storage_invariant)?;
            storage_check(
                accounting.injected_faults >= 1 && accounting.open_handles == 0,
                1_213,
            )?;
            storage_check(
                vfs.file_bytes(&keep).map_err(storage_failure)? == KNOWN_GOOD,
                1_214,
            )?;
            Ok(KNOWN_GOOD.len() as u64)
        }
        StorageFault::ShortWrite => {
            let short_path = storage_path("short.bin")?;
            let plan = storage_fault_plan(vec![storage_rule(
                VfsOperation::Write,
                Some(short_path.clone()),
                FaultOutcome::ShortWrite { accepted_bytes: 3 },
            )])?;
            let mut vfs = Vfs::with_faults(storage_limits(), plan)
                .map_err(storage_limits_failure)?;
            let keep = storage_path("keep-short.bin")?;
            write_durable_file(&mut vfs, &keep, KNOWN_GOOD)?;
            vfs.sync_dir(&VfsPath::root()).map_err(storage_failure)?;
            let handle = vfs.create_new_file(&short_path).map_err(storage_failure)?;
            let error = vfs.write_all(handle, b"abcde");
            storage_check(
                matches!(
                    &error,
                    Err(StorageError::ShortWrite {
                        requested_bytes: 5,
                        written_bytes: 3,
                        ..
                    })
                ),
                1_221,
            )?;
            let partial = vfs.file_bytes(&short_path).map_err(storage_failure)?;
            let expected_partial: &[u8] = b"abc";
            storage_check(partial == expected_partial, 1_222)?;
            vfs.close(handle).map_err(storage_failure)?;
            vfs.remove_file(&short_path).map_err(storage_failure)?;
            vfs.sync_dir(&VfsPath::root()).map_err(storage_failure)?;
            let accounting = vfs.verify_invariants().map_err(storage_invariant)?;
            storage_check(
                accounting.short_writes == 1 && accounting.open_handles == 0,
                1_223,
            )?;
            storage_check(
                vfs.file_bytes(&keep).map_err(storage_failure)? == KNOWN_GOOD,
                1_224,
            )?;
            Ok(3)
        }
        StorageFault::CrashBeforeSync => {
            let before = storage_path("before.bin")?;
            let plan = storage_fault_plan(vec![storage_rule(
                VfsOperation::SyncFile,
                Some(before.clone()),
                FaultOutcome::CrashBefore,
            )])?;
            let mut vfs = Vfs::with_faults(storage_limits(), plan)
                .map_err(storage_limits_failure)?;
            let handle = vfs.create_new_file(&before).map_err(storage_failure)?;
            vfs.write_all(handle, b"abc").map_err(storage_failure)?;
            vfs.flush(handle).map_err(storage_failure)?;
            vfs.sync_dir(&VfsPath::root()).map_err(storage_failure)?;
            let error = vfs.sync_file(handle);
            storage_check(matches!(&error, Err(StorageError::Crashed { .. })), 1_231)?;
            storage_check(
                vfs.file_bytes(&before).map_err(storage_failure)?.is_empty(),
                1_232,
            )?;
            let accounting = vfs.verify_invariants().map_err(storage_invariant)?;
            storage_check(accounting.crashes == 1, 1_233)?;
            Ok(0)
        }
        StorageFault::CrashAfterSync => {
            let after = storage_path("after.bin")?;
            let plan = storage_fault_plan(vec![storage_rule(
                VfsOperation::SyncFile,
                Some(after.clone()),
                FaultOutcome::CrashAfter,
            )])?;
            let mut vfs = Vfs::with_faults(storage_limits(), plan)
                .map_err(storage_limits_failure)?;
            let handle = vfs.create_new_file(&after).map_err(storage_failure)?;
            vfs.write_all(handle, b"xyz").map_err(storage_failure)?;
            vfs.flush(handle).map_err(storage_failure)?;
            vfs.sync_dir(&VfsPath::root()).map_err(storage_failure)?;
            let result = vfs.sync_file(handle);
            storage_check(result.is_ok(), 1_241)?;
            let bytes = vfs.file_bytes(&after).map_err(storage_failure)?;
            let expected_bytes: &[u8] = b"xyz";
            storage_check(bytes == expected_bytes, 1_242)?;
            let metadata = vfs.symlink_metadata(&after).map_err(storage_failure)?;
            storage_check(
                metadata.durable_bytes == 3 && metadata.size_bytes == 3,
                1_243,
            )?;
            let accounting = vfs.verify_invariants().map_err(storage_invariant)?;
            storage_check(accounting.crashes == 1, 1_244)?;
            Ok(3)
        }
        StorageFault::MarkerCleanupFailure => {
            let rec = storage_path("rec")?;
            let artifact = storage_path("rec/marker-test.mcap")?;
            let marker_paths =
                recording_marker_paths(&artifact).map_err(finalization_failure)?;
            let plan = storage_fault_plan(vec![storage_rule(
                VfsOperation::RemoveFile,
                Some(marker_paths.marker.clone()),
                FaultOutcome::IoError {
                    class: IoErrorClass::PermissionDenied,
                },
            )])?;
            let mut vfs = Vfs::with_faults(storage_limits(), plan)
                .map_err(storage_limits_failure)?;
            vfs.create_dir(&rec).map_err(storage_failure)?;
            vfs.sync_dir(&VfsPath::root()).map_err(storage_failure)?;
            let handle = vfs.create_new_file(&artifact).map_err(storage_failure)?;
            let mut marker = RecordingMarker::begin(&mut vfs, &artifact)
                .map_err(finalization_failure)?;
            vfs.write_all(handle, b"payload")
                .map_err(storage_failure)?;
            vfs.flush(handle).map_err(storage_failure)?;
            vfs.sync_file(handle).map_err(storage_failure)?;
            vfs.close(handle).map_err(storage_failure)?;
            vfs.sync_dir(&rec).map_err(storage_failure)?;
            let finish_result = marker.finish(&mut vfs);
            let error = match finish_result {
                Err(error) => error,
                Ok(()) => return Err(SimulationError::Invariant { code: 1_251 }),
            };
            storage_check(
                error.stage == FinalizationStage::RemoveMarker
                    && error.recovery_retained
                    && matches!(
                        &error.cause,
                        Some(StorageError::Io {
                            class: IoErrorClass::PermissionDenied,
                            ..
                        })
                    ),
                1_252,
            )?;
            storage_check(
                marker.state()
                    == RecordingMarkerState::RecoveryRetained {
                        marker_present: true,
                    },
                1_253,
            )?;
            storage_check(
                vfs.symlink_metadata(&marker_paths.marker).is_ok()
                    && vfs.symlink_metadata(&marker_paths.recovery).is_ok(),
                1_254,
            )?;
            let expected_payload: &[u8] = b"payload";
            storage_check(
                vfs.file_bytes(&artifact).map_err(storage_failure)? == expected_payload,
                1_255,
            )?;
            marker.finish(&mut vfs).map_err(finalization_failure)?;
            storage_check(
                vfs.symlink_metadata(&marker_paths.marker).is_err()
                    && vfs.symlink_metadata(&marker_paths.recovery).is_err(),
                1_256,
            )?;
            let expectation =
                FinalizationExpectation::new(FinalizationProtocol::NativeRecordingMcap, &artifact)
                    .with_marker(&marker_paths.marker)
                    .with_recovery(&marker_paths.recovery);
            verify_expectation(&vfs, &expectation)?;
            Ok(7)
        }
        StorageFault::StaleCorruptArtifact => {
            let mut vfs = Vfs::new(storage_limits()).map_err(storage_limits_failure)?;
            let rec = storage_path("rec")?;
            vfs.create_dir(&rec).map_err(storage_failure)?;
            vfs.sync_dir(&VfsPath::root()).map_err(storage_failure)?;
            let corrupt = storage_path("rec/stale.mcap")?;
            let mut bytes = encode_mcap_artifact(&[(McapChannel::Events, 1, b"stale")]);
            let truncated_len = bytes.len().saturating_sub(4);
            bytes.truncate(truncated_len);
            write_durable_file(&mut vfs, &corrupt, &bytes)?;
            vfs.sync_dir(&rec).map_err(storage_failure)?;
            let validation_failed = match validate_mcap_path(&vfs, &corrupt) {
                Err(error) => matches!(&error.kind, FinalizationErrorKind::Validation(_)),
                Ok(_) => false,
            };
            storage_check(validation_failed, 1_261)?;
            let quarantine = storage_path("rec/stale.mcap.quarantine")?;
            quarantine_artifact(&mut vfs, &corrupt, &quarantine)
                .map_err(finalization_failure)?;
            storage_check(vfs.symlink_metadata(&corrupt).is_err(), 1_262)?;
            storage_check(
                vfs.file_bytes(&quarantine).map_err(storage_failure)? == bytes.as_slice(),
                1_263,
            )?;
            let other = storage_path("rec/other.mcap")?;
            write_durable_file(&mut vfs, &other, KNOWN_GOOD)?;
            vfs.sync_dir(&rec).map_err(storage_failure)?;
            let collision = match quarantine_artifact(&mut vfs, &other, &quarantine) {
                Err(error) => error.kind == FinalizationErrorKind::DestinationExists,
                Ok(()) => false,
            };
            storage_check(collision, 1_264)?;
            storage_check(
                vfs.file_bytes(&other).map_err(storage_failure)? == KNOWN_GOOD,
                1_265,
            )?;
            storage_check(
                vfs.file_bytes(&quarantine).map_err(storage_failure)? == bytes.as_slice(),
                1_266,
            )?;
            vfs.verify_invariants().map_err(storage_invariant)?;
            Ok(bytes.len() as u64)
        }
        StorageFault::SourceMutation => {
            let mut vfs = Vfs::new(storage_limits()).map_err(storage_limits_failure)?;
            let clips = storage_path("clips")?;
            vfs.create_dir(&clips).map_err(storage_failure)?;
            vfs.sync_dir(&VfsPath::root()).map_err(storage_failure)?;
            let source = storage_path("clips/mutate.mcap")?;
            let source_bytes =
                encode_mcap_artifact(&[(McapChannel::Events, 200, b"source")]);
            write_durable_file(&mut vfs, &source, &source_bytes)?;
            let clip_source = storage_path("clips/mutate-clip.mcap")?;
            write_durable_file(&mut vfs, &clip_source, &source_bytes)?;
            vfs.sync_dir(&clips).map_err(storage_failure)?;
            let output = storage_path("clips/mutate.idx")?;
            let index_result = write_replay_index(
                &mut vfs,
                &source,
                &output,
                b"index",
                |vfs| append_mutation(vfs, &source),
            );
            let index_changed = match index_result {
                Err(error) => matches!(&error.kind, FinalizationErrorKind::SourceChanged { .. }),
                Ok(_) => false,
            };
            storage_check(index_changed, 1_271)?;
            storage_check(vfs.symlink_metadata(&output).is_err(), 1_272)?;
            let clip_output = storage_path("clips/mutated-out.mcap")?;
            let clip_temp =
                clip_temporary_path(&clip_output, 42, 8).map_err(finalization_failure)?;
            let payload = encode_mcap_artifact(&[(McapChannel::Events, 50, b"clip")]);
            let request = ClipRequest {
                start_us: 0,
                end_us_exclusive: 100,
                mode: ClipMode::OriginalEvents,
                filter_count: 0,
                decoded_sensor_bytes: 128,
                output_payload_bytes: payload.len() as u64,
                limits: ClipLimits {
                    max_decoded_sensor_bytes: 4096,
                    max_output_payload_bytes: 4096,
                },
            };
            let clip_result = export_clip(
                &mut vfs,
                &clip_source,
                &clip_output,
                &clip_temp,
                &request,
                &payload,
                |vfs| append_mutation(vfs, &clip_source),
            );
            let clip_changed = match clip_result {
                Err(error) => matches!(&error.kind, FinalizationErrorKind::SourceChanged { .. }),
                Ok(_) => false,
            };
            storage_check(clip_changed, 1_273)?;
            storage_check(
                vfs.symlink_metadata(&clip_output).is_err()
                    && vfs.symlink_metadata(&clip_temp).is_err(),
                1_274,
            )?;
            let source_len = vfs.file_bytes(&source).map_err(storage_failure)?.len();
            let clip_source_len = vfs
                .file_bytes(&clip_source)
                .map_err(storage_failure)?
                .len();
            storage_check(
                source_len > source_bytes.len() && clip_source_len > source_bytes.len(),
                1_275,
            )?;
            vfs.verify_invariants().map_err(storage_invariant)?;
            Ok((source_len + clip_source_len) as u64)
        }
    }
}

pub(crate) struct StorageSimulation {
    seed: SimSeed,
    rng: DetRng,
    vfs: Option<Vfs>,
    requested_faults: Vec<StorageFault>,
    faults_applied: u64,
    faults_verified: u64,
    expectations: Vec<FinalizationExpectation>,
    accounting: Option<StorageAccounting>,
    state_hash: Option<String>,
    crash_verified: bool,
    finalization_verified: bool,
    phase_index: usize,
    pending_wake: Option<WakeId>,
    complete: bool,
}

impl StorageSimulation {
    pub(crate) fn new(seed: SimSeed) -> Self {
        let rng = RngStream::new(seed, RngDomain::Storage, STORAGE_ACTOR, 0).generator();
        Self {
            seed,
            rng,
            vfs: None,
            requested_faults: Vec::new(),
            faults_applied: 0,
            faults_verified: 0,
            expectations: Vec::new(),
            accounting: None,
            state_hash: None,
            crash_verified: false,
            finalization_verified: false,
            phase_index: 0,
            pending_wake: None,
            complete: false,
        }
    }

    fn schedule_next_phase(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let jitter = self.rng.below(STORAGE_STEP_JITTER_NS + 1);
        let delay = SimDuration::from_nanoseconds(STORAGE_STEP_BASE_NS + jitter);
        let wake_at = context.wake_at_after(delay)?;
        let wake_id = context.schedule_wake(STORAGE_ACTOR, wake_at, WakeReason::StorageStep)?;
        self.pending_wake = Some(wake_id);
        Ok(())
    }

    fn run_phase(
        &mut self,
        phase: StorageTracePhase,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        match phase {
            StorageTracePhase::Prepare => self.phase_prepare(context),
            StorageTracePhase::RawEvt3 => self.phase_raw_evt3(context),
            StorageTracePhase::McapRecording => self.phase_mcap_recording(context),
            StorageTracePhase::DerivedMcap => self.phase_derived_mcap(context),
            StorageTracePhase::NativeRrd => self.phase_native_rrd(context),
            StorageTracePhase::StagedRrd => self.phase_staged_rrd(context),
            StorageTracePhase::ExportDirectory => self.phase_export_directory(context),
            StorageTracePhase::PiezoSpool => self.phase_piezo_spool(context),
            StorageTracePhase::Settings => self.phase_settings(context),
            StorageTracePhase::ReplayIndex => self.phase_replay_index(context),
            StorageTracePhase::ClipExport => self.phase_clip_export(context),
            StorageTracePhase::Quarantine => self.phase_quarantine(context),
            StorageTracePhase::CrashRecovery => self.phase_crash_recovery(context),
            StorageTracePhase::StorageFault => self.phase_storage_fault(context),
            StorageTracePhase::Accounting => self.phase_accounting(context),
            StorageTracePhase::Finalize => self.phase_finalize(context),
        }
    }

    fn phase_prepare(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let bytes = {
            let vfs = self
                .vfs
                .as_mut()
                .ok_or(SimulationError::Invariant { code: 901 })?;
            let rec = storage_path("rec")?;
            let out = storage_path("out")?;
            let clips = storage_path("clips")?;
            vfs.create_dir(&rec).map_err(storage_failure)?;
            vfs.create_dir(&out).map_err(storage_failure)?;
            vfs.create_dir(&clips).map_err(storage_failure)?;
            vfs.sync_dir(&VfsPath::root()).map_err(storage_failure)?;
            let source = storage_path("clips/source.mcap")?;
            let source_bytes =
                encode_mcap_artifact(&[(McapChannel::Events, 100, b"source-events")]);
            write_durable_file(vfs, &source, &source_bytes)?;
            vfs.sync_dir(&clips).map_err(storage_failure)?;
            source_bytes.len() as u64
        };
        record_storage_phase(
            context,
            StorageTracePhase::Prepare,
            StorageTraceOutcome::Completed,
            bytes,
            1,
        )
    }

    fn phase_raw_evt3(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let mut payload_a = [0_u8; 8];
        let mut payload_b = [0_u8; 6];
        self.rng.fill_bytes(&mut payload_a);
        self.rng.fill_bytes(&mut payload_b);
        let seed = self.seed.value();
        let (bytes, entries, expectation) = {
            let vfs = self
                .vfs
                .as_mut()
                .ok_or(SimulationError::Invariant { code: 902 })?;
            let recording_path = storage_path("rec/trial.mcap")?;
            let rec = storage_path("rec")?;
            let mut recording = RawEvt3Recording::create(
                vfs,
                &recording_path,
                1_000 + seed % 1_000,
                1_280,
                720,
            )
            .map_err(finalization_failure)?;
            let raw_path = recording.path().clone();
            recording
                .admit_block(vfs, 2_000 + seed % 1_000, 500, &payload_a)
                .map_err(finalization_failure)?;
            recording
                .admit_block(vfs, 2_001 + seed % 1_000, 600, &payload_b)
                .map_err(finalization_failure)?;
            let receipt = recording
                .finish(vfs, 3_000 + seed % 1_000)
                .map_err(finalization_failure)?;
            vfs.sync_dir(&rec).map_err(storage_failure)?;
            validate_raw_path(vfs, &raw_path).map_err(finalization_failure)?;
            let expectation =
                FinalizationExpectation::new(FinalizationProtocol::RawEvt3Evidence, &raw_path);
            verify_expectation(vfs, &expectation)?;
            (receipt.file_bytes, receipt.blocks_written, expectation)
        };
        self.expectations.push(expectation);
        record_storage_phase(
            context,
            StorageTracePhase::RawEvt3,
            StorageTraceOutcome::Completed,
            bytes,
            entries,
        )
    }

    fn phase_mcap_recording(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let seed = self.seed.value();
        let (bytes, entries, expectation) = {
            let vfs = self
                .vfs
                .as_mut()
                .ok_or(SimulationError::Invariant { code: 903 })?;
            let path = storage_path("rec/session.mcap")?;
            let mut recording =
                McapRecording::create(vfs, &path).map_err(finalization_failure)?;
            let marker_paths =
                recording_marker_paths(&path).map_err(finalization_failure)?;
            recording
                .append_record(vfs, McapChannel::Events, 1_000 + seed % 1_000, b"events")
                .map_err(finalization_failure)?;
            recording
                .append_record(vfs, McapChannel::Triggers, 2_000, b"trig")
                .map_err(finalization_failure)?;
            recording
                .append_record(vfs, McapChannel::Piezo, 2_500, b"piezo")
                .map_err(finalization_failure)?;
            let receipt = recording
                .finalize(vfs, 12_345 + seed % 1_000)
                .map_err(finalization_failure)?;
            validate_mcap_path(vfs, &path).map_err(finalization_failure)?;
            let expectation =
                FinalizationExpectation::new(FinalizationProtocol::NativeRecordingMcap, &path)
                    .with_marker(&marker_paths.marker)
                    .with_recovery(&marker_paths.recovery);
            verify_expectation(vfs, &expectation)?;
            (receipt.bytes_written, receipt.records, expectation)
        };
        self.expectations.push(expectation);
        record_storage_phase(
            context,
            StorageTracePhase::McapRecording,
            StorageTraceOutcome::Completed,
            bytes,
            entries,
        )
    }

    fn phase_derived_mcap(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let (bytes, expectation) = {
            let vfs = self
                .vfs
                .as_mut()
                .ok_or(SimulationError::Invariant { code: 904 })?;
            let path = storage_path("out/derived.mcap")?;
            let (mut reservation, handle) =
                DerivedMcapReservation::reserve(vfs, &path).map_err(finalization_failure)?;
            let marker = reservation.marker().clone();
            let payload: &[u8] = b"derived";
            vfs.write_all(handle, payload).map_err(storage_failure)?;
            vfs.flush(handle).map_err(storage_failure)?;
            vfs.sync_file(handle).map_err(storage_failure)?;
            vfs.close(handle).map_err(storage_failure)?;
            reservation.commit(vfs).map_err(finalization_failure)?;
            let expectation =
                FinalizationExpectation::new(FinalizationProtocol::DerivedMcap, &path)
                    .with_marker(&marker);
            verify_expectation(vfs, &expectation)?;
            reservation.release(vfs).map_err(finalization_failure)?;
            (payload.len() as u64, expectation)
        };
        self.expectations.push(expectation);
        record_storage_phase(
            context,
            StorageTracePhase::DerivedMcap,
            StorageTraceOutcome::Completed,
            bytes,
            1,
        )
    }

    fn phase_native_rrd(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let (bytes, expectation) = {
            let vfs = self
                .vfs
                .as_mut()
                .ok_or(SimulationError::Invariant { code: 905 })?;
            let destination = storage_path("out/final.rrd")?;
            let mut reservation =
                RrdReservation::reserve(vfs, &destination).map_err(finalization_failure)?;
            let marker = reservation.marker().clone();
            let recovery = reservation.recovery().clone();
            let receipt = write_rrd_artifact(
                vfs,
                &destination,
                b"rrd-payload",
                RrdOpen::Existing,
            )
            .map_err(finalization_failure)?;
            validate_rrd_path(vfs, &destination, 1_024).map_err(finalization_failure)?;
            reservation
                .commit(vfs, |vfs| {
                    validate_rrd_path(vfs, &destination, 1_024).map(|_| ())
                })
                .map_err(finalization_failure)?;
            let expectation =
                FinalizationExpectation::new(FinalizationProtocol::NativeRrd, &destination)
                    .with_marker(&marker)
                    .with_recovery(&recovery);
            verify_expectation(vfs, &expectation)?;
            (receipt.file_bytes, expectation)
        };
        self.expectations.push(expectation);
        record_storage_phase(
            context,
            StorageTracePhase::NativeRrd,
            StorageTraceOutcome::Completed,
            bytes,
            1,
        )
    }

    fn phase_staged_rrd(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let (bytes, expectation) = {
            let vfs = self
                .vfs
                .as_mut()
                .ok_or(SimulationError::Invariant { code: 906 })?;
            let destination = storage_path("out/staged.rrd")?;
            let staging = storage_path("out/.prophesee-rrd-sim")?;
            let out = storage_path("out")?;
            let mut publication =
                StagedRrdPublication::create(vfs, &destination, &staging, 1_024)
                    .map_err(finalization_failure)?;
            let staged = publication.staged_path().clone();
            let marker = publication.marker().clone();
            let recovery = publication.recovery().clone();
            let mut writer =
                RrdArtifactWriter::create_new(vfs, &staged).map_err(finalization_failure)?;
            writer
                .append_payload(vfs, b"staged-rrd-payload")
                .map_err(finalization_failure)?;
            writer.finish(vfs).map_err(finalization_failure)?;
            let bytes = publication.commit(vfs).map_err(finalization_failure)?;
            publication.release(vfs).map_err(finalization_failure)?;
            vfs.sync_dir(&out).map_err(storage_failure)?;
            let expectation =
                FinalizationExpectation::new(FinalizationProtocol::StagedRrd, &destination)
                    .with_staging(&staged)
                    .with_marker(&marker)
                    .with_recovery(&recovery);
            verify_expectation(vfs, &expectation)?;
            (bytes, expectation)
        };
        self.expectations.push(expectation);
        record_storage_phase(
            context,
            StorageTracePhase::StagedRrd,
            StorageTraceOutcome::Completed,
            bytes,
            1,
        )
    }

    fn phase_export_directory(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let (bytes, expectation) = {
            let vfs = self
                .vfs
                .as_mut()
                .ok_or(SimulationError::Invariant { code: 907 })?;
            let directory = storage_path("export")?;
            let mut export =
                ExportDirectory::reserve(vfs, &directory).map_err(finalization_failure)?;
            let marker = export.marker().clone();
            let events = storage_path("export/events.bin")?;
            let payload: &[u8] = b"events";
            write_durable_file(vfs, &events, payload)?;
            vfs.sync_dir(&directory).map_err(storage_failure)?;
            export.commit(vfs).map_err(finalization_failure)?;
            vfs.sync_dir(&VfsPath::root()).map_err(storage_failure)?;
            let expectation =
                FinalizationExpectation::new(FinalizationProtocol::ExportDirectory, &directory)
                    .with_marker(&marker);
            verify_expectation(vfs, &expectation)?;
            export.release(vfs).map_err(finalization_failure)?;
            (payload.len() as u64, expectation)
        };
        self.expectations.push(expectation);
        record_storage_phase(
            context,
            StorageTracePhase::ExportDirectory,
            StorageTraceOutcome::Completed,
            bytes,
            1,
        )
    }

    fn phase_piezo_spool(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let seed = self.seed.value();
        let (bytes, entries, expectation) = {
            let vfs = self
                .vfs
                .as_mut()
                .ok_or(SimulationError::Invariant { code: 908 })?;
            let recording = storage_path("rec/session.mcap")?;
            let rec = storage_path("rec")?;
            let mut writer =
                PiezoSpoolWriter::create_new(vfs, &recording).map_err(finalization_failure)?;
            let base = 100 + seed % 100;
            let samples = [
                PiezoSample {
                    device_us: base,
                    raw: 7,
                    host_mono_ns: 1_000_000,
                },
                PiezoSample {
                    device_us: base + 40,
                    raw: 8,
                    host_mono_ns: 1_100_000,
                },
            ];
            writer
                .append_batch(vfs, &samples)
                .map_err(finalization_failure)?;
            let receipt = writer.finish(vfs).map_err(finalization_failure)?;
            vfs.sync_dir(&rec).map_err(storage_failure)?;
            let summary = read_piezo_spool(vfs, &receipt.path).map_err(finalization_failure)?;
            storage_check(
                summary.records == receipt.records
                    && summary.payload_bytes == receipt.payload_bytes
                    && summary.file_bytes == receipt.file_bytes,
                1_301,
            )?;
            let expectation = FinalizationExpectation::new(
                FinalizationProtocol::PiezoSpool,
                &receipt.path,
            );
            verify_expectation(vfs, &expectation)?;
            (receipt.file_bytes, receipt.records, expectation)
        };
        self.expectations.push(expectation);
        record_storage_phase(
            context,
            StorageTracePhase::PiezoSpool,
            StorageTraceOutcome::Completed,
            bytes,
            entries,
        )
    }

    fn phase_settings(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let name = format!("settings-{}.conf", self.seed.value() % 11);
        let path = storage_path(&name)?;
        let (bytes, expectation) = {
            let vfs = self
                .vfs
                .as_mut()
                .ok_or(SimulationError::Invariant { code: 909 })?;
            let mut store = SettingsStore::new(&path, 7);
            let first = SettingsDocument::parse(
                b"output_dir=/tmp/events\naccumulation_ms=50\n",
            )
            .map_err(finalization_failure)?;
            store.save(vfs, &first).map_err(finalization_failure)?;
            let second = SettingsDocument::parse(b"output_dir=/tmp/second\n")
                .map_err(finalization_failure)?;
            store.save(vfs, &second).map_err(finalization_failure)?;
            let loaded = store.load(vfs).map_err(finalization_failure)?;
            storage_check(
                loaded.as_ref().map(SettingsDocument::bytes) == Some(second.bytes()),
                1_311,
            )?;
            let handle = vfs
                .open_truncate_file(&path, TruncateOpen::Existing)
                .map_err(storage_failure)?;
            let corrupt: &[u8] = b"broken-line-without-separator\n";
            vfs.write_all(handle, corrupt).map_err(storage_failure)?;
            vfs.flush(handle).map_err(storage_failure)?;
            vfs.sync_file(handle).map_err(storage_failure)?;
            vfs.close(handle).map_err(storage_failure)?;
            vfs.sync_dir(&VfsPath::root()).map_err(storage_failure)?;
            let save_blocked = match store.save(vfs, &first) {
                Err(error) => error.kind == FinalizationErrorKind::RecoveryRequired,
                Ok(_) => false,
            };
            storage_check(save_blocked, 1_312)?;
            let recovered = store.recover(vfs, &first).map_err(finalization_failure)?;
            let backup = recovered
                .backup
                .clone()
                .ok_or(SimulationError::Invariant { code: 1_313 })?;
            let backup_bytes = vfs.file_bytes(&backup).map_err(storage_failure)?;
            storage_check(backup_bytes == corrupt, 1_314)?;
            let expectation =
                FinalizationExpectation::new(FinalizationProtocol::Settings, &path)
                    .with_staging(&recovered.temporary);
            verify_expectation(vfs, &expectation)?;
            (recovered.bytes_written, expectation)
        };
        self.expectations.push(expectation);
        record_storage_phase(
            context,
            StorageTracePhase::Settings,
            StorageTraceOutcome::Completed,
            bytes,
            1,
        )
    }

    fn phase_replay_index(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let (bytes, expectation) = {
            let vfs = self
                .vfs
                .as_mut()
                .ok_or(SimulationError::Invariant { code: 910 })?;
            let source = storage_path("clips/source.mcap")?;
            let output = storage_path("clips/source.idx")?;
            let receipt = write_replay_index(vfs, &source, &output, b"index-payload", |_vfs| {
                Ok(())
            })
            .map_err(finalization_failure)?;
            validate_replay_index_path(vfs, &output).map_err(finalization_failure)?;
            let expectation =
                FinalizationExpectation::new(FinalizationProtocol::ReplayIndex, &output);
            verify_expectation(vfs, &expectation)?;
            (receipt.summary.file_bytes, expectation)
        };
        self.expectations.push(expectation);
        record_storage_phase(
            context,
            StorageTracePhase::ReplayIndex,
            StorageTraceOutcome::Completed,
            bytes,
            1,
        )
    }

    fn phase_clip_export(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let temporary_seed = self.seed.value() % 100;
        let (bytes, expectation) = {
            let vfs = self
                .vfs
                .as_mut()
                .ok_or(SimulationError::Invariant { code: 911 })?;
            let source = storage_path("clips/source.mcap")?;
            let output = storage_path("clips/out.mcap")?;
            let clips = storage_path("clips")?;
            let temporary = clip_temporary_path(&output, 42, temporary_seed)
                .map_err(finalization_failure)?;
            let payload = encode_mcap_artifact(&[(McapChannel::Events, 50, b"clipped")]);
            let request = ClipRequest {
                start_us: 0,
                end_us_exclusive: 100,
                mode: ClipMode::OriginalEvents,
                filter_count: 0,
                decoded_sensor_bytes: 128,
                output_payload_bytes: payload.len() as u64,
                limits: ClipLimits {
                    max_decoded_sensor_bytes: 4_096,
                    max_output_payload_bytes: 4_096,
                },
            };
            let receipt = export_clip(
                vfs,
                &source,
                &output,
                &temporary,
                &request,
                &payload,
                |_vfs| Ok(()),
            )
            .map_err(finalization_failure)?;
            vfs.sync_dir(&clips).map_err(storage_failure)?;
            validate_mcap_path(vfs, &output).map_err(finalization_failure)?;
            let expectation =
                FinalizationExpectation::new(FinalizationProtocol::ClipExport, &output)
                    .with_staging(&temporary);
            verify_expectation(vfs, &expectation)?;
            (receipt.bytes_written, expectation)
        };
        self.expectations.push(expectation);
        record_storage_phase(
            context,
            StorageTracePhase::ClipExport,
            StorageTraceOutcome::Completed,
            bytes,
            1,
        )
    }

    fn phase_quarantine(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let bytes = {
            let vfs = self
                .vfs
                .as_mut()
                .ok_or(SimulationError::Invariant { code: 912 })?;
            let clips = storage_path("clips")?;
            let corrupt = storage_path("clips/corrupt.idx")?;
            let corrupt_bytes: &[u8] = b"not-an-index";
            write_durable_file(vfs, &corrupt, corrupt_bytes)?;
            vfs.sync_dir(&clips).map_err(storage_failure)?;
            let validation_failed = match validate_replay_index_path(vfs, &corrupt) {
                Err(error) => matches!(&error.kind, FinalizationErrorKind::Validation(_)),
                Ok(_) => false,
            };
            storage_check(validation_failed, 1_321)?;
            let quarantine = storage_path("clips/corrupt.idx.quarantine")?;
            quarantine_artifact(vfs, &corrupt, &quarantine).map_err(finalization_failure)?;
            storage_check(vfs.symlink_metadata(&corrupt).is_err(), 1_322)?;
            storage_check(
                vfs.file_bytes(&quarantine).map_err(storage_failure)? == corrupt_bytes,
                1_323,
            )?;
            let other = storage_path("clips/other.idx")?;
            write_durable_file(vfs, &other, KNOWN_GOOD)?;
            vfs.sync_dir(&clips).map_err(storage_failure)?;
            let collision = match quarantine_artifact(vfs, &other, &quarantine) {
                Err(error) => error.kind == FinalizationErrorKind::DestinationExists,
                Ok(()) => false,
            };
            storage_check(collision, 1_324)?;
            storage_check(
                vfs.file_bytes(&other).map_err(storage_failure)? == KNOWN_GOOD,
                1_325,
            )?;
            storage_check(
                vfs.file_bytes(&quarantine).map_err(storage_failure)? == corrupt_bytes,
                1_326,
            )?;
            corrupt_bytes.len() as u64
        };
        record_storage_phase(
            context,
            StorageTracePhase::Quarantine,
            StorageTraceOutcome::Quarantined,
            bytes,
            1,
        )
    }

    fn phase_crash_recovery(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let expectations = self.expectations.clone();
        let (report, durable_artifacts) = {
            let vfs = self
                .vfs
                .as_mut()
                .ok_or(SimulationError::Invariant { code: 913 })?;
            let volatile = storage_path("rec/volatile.bin")?;
            let handle = vfs.create_new_file(&volatile).map_err(storage_failure)?;
            vfs.write_all(handle, b"volatile")
                .map_err(storage_failure)?;
            let report = vfs.crash();
            storage_check(report.discarded_handles >= 1, 1_331)?;
            storage_check(report.discarded_files >= 1, 1_332)?;
            storage_check(vfs.symlink_metadata(&volatile).is_err(), 1_333)?;
            let mut durable_artifacts = 0_u64;
            for expectation in &expectations {
                verify_expectation(vfs, expectation)?;
                durable_artifacts = durable_artifacts.saturating_add(1);
            }
            vfs.verify_invariants().map_err(storage_invariant)?;
            (report, durable_artifacts)
        };
        storage_event(
            context,
            StorageTraceEvent::Crash {
                discarded_handles: report.discarded_handles,
                discarded_files: report.discarded_files,
                discarded_bytes: report.discarded_bytes,
                truncated_files: report.truncated_files,
                lost_volatile_bytes: report.lost_volatile_bytes,
                durable_artifacts,
                verified: true,
            },
        )?;
        self.crash_verified = true;
        record_storage_phase(
            context,
            StorageTracePhase::CrashRecovery,
            StorageTraceOutcome::Completed,
            0,
            durable_artifacts,
        )
    }

    fn phase_storage_fault(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let faults = self.requested_faults.clone();
        if faults.is_empty() {
            return record_storage_phase(
                context,
                StorageTracePhase::StorageFault,
                StorageTraceOutcome::NotRequested,
                0,
                0,
            );
        }
        let mut bytes = 0_u64;
        let mut entries = 0_u64;
        for fault in faults {
            let written = run_storage_fault(fault)?;
            storage_event(
                context,
                StorageTraceEvent::Fault {
                    fault,
                    injected: true,
                    recovered: true,
                    durable_after: true,
                },
            )?;
            self.faults_verified = self.faults_verified.saturating_add(1);
            bytes = bytes.saturating_add(written);
            entries = entries.saturating_add(1);
        }
        record_storage_phase(
            context,
            StorageTracePhase::StorageFault,
            StorageTraceOutcome::Recovered,
            bytes,
            entries,
        )
    }

    fn phase_accounting(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let (accounting, nodes, limits) = {
            let vfs = self
                .vfs
                .as_ref()
                .ok_or(SimulationError::Invariant { code: 914 })?;
            let accounting = vfs.verify_invariants().map_err(storage_invariant)?;
            let nodes = accounting
                .file_inodes
                .saturating_add(accounting.directories)
                .saturating_add(accounting.symlinks);
            (accounting, nodes, vfs.limits())
        };
        self.accounting = Some(accounting);
        self.state_hash = self
            .vfs
            .as_ref()
            .map(|vfs| vfs.state_hash().to_hex());
        storage_event(
            context,
            StorageTraceEvent::Accounting {
                total_file_bytes: accounting.total_file_bytes,
                durable_file_bytes: accounting.durable_file_bytes,
                peak_file_bytes: accounting.peak_file_bytes,
                capacity_bytes: limits.capacity_bytes,
                open_handles: accounting.open_handles,
                handle_limit: u64::from(limits.max_open_handles),
                nodes,
                node_limit: u64::from(limits.max_nodes),
                history_dropped: accounting.history_dropped,
            },
        )?;
        record_storage_phase(
            context,
            StorageTracePhase::Accounting,
            StorageTraceOutcome::Completed,
            accounting.total_file_bytes,
            nodes,
        )
    }

    fn phase_finalize(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let artifacts = self.expectations.len() as u64;
        let verified = self.crash_verified && self.accounting.is_some() && artifacts > 0;
        storage_check(verified, 1_341)?;
        self.finalization_verified = true;
        record_storage_phase(
            context,
            StorageTracePhase::Finalize,
            StorageTraceOutcome::Completed,
            0,
            artifacts,
        )?;
        storage_event(
            context,
            StorageTraceEvent::Finalize {
                artifacts,
                faults_recovered: self.faults_verified,
                verified,
            },
        )
    }
}

impl Simulation for StorageSimulation {
    fn start(&mut self, context: &mut ScenarioContext<'_>) -> Result<(), SimulationError> {
        let mut faults = Vec::new();
        for fault in StorageFault::ALL {
            match context.take_fault(FaultTarget::Storage {
                ordinal: fault.ordinal(),
            })? {
                None => {}
                Some(FaultSpec::Storage { fault: planned, .. }) if planned == fault => {
                    faults.push(fault);
                    self.faults_applied = self.faults_applied.saturating_add(1);
                }
                Some(_) => {
                    return Err(SimulationError::InvalidFault {
                        index: fault.ordinal(),
                    });
                }
            }
        }
        self.requested_faults = faults;
        let vfs = Vfs::new(storage_limits()).map_err(storage_limits_failure)?;
        self.vfs = Some(vfs);
        self.schedule_next_phase(context)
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
                if actor != STORAGE_ACTOR
                    || reason != WakeReason::StorageStep
                    || self.pending_wake != Some(wake_id)
                {
                    return Err(SimulationError::UnexpectedWake { actor, reason });
                }
                self.pending_wake = None;
                let Some(phase) = STORAGE_PHASES.get(self.phase_index).copied() else {
                    return Err(SimulationError::Invariant { code: 1_103 });
                };
                self.phase_index = self.phase_index.saturating_add(1);
                self.run_phase(phase, context)?;
                if self.phase_index < STORAGE_PHASES.len() {
                    self.schedule_next_phase(context)?;
                } else {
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
        let accounting = self.accounting;
        let state_hash = self.state_hash.clone().unwrap_or_else(|| {
            self.vfs
                .as_ref()
                .map(|vfs| vfs.state_hash().to_hex())
                .unwrap_or_default()
        });
        let mut output = String::new();
        let _ = writeln!(output, "capture-sim-output 1");
        let _ = writeln!(output, "scenario=storage_lifecycle");
        let _ = writeln!(output, "seed={}", self.seed.value());
        let _ = writeln!(output, "faults_applied={}", self.faults_applied);
        let _ = writeln!(output, "faults_verified={}", self.faults_verified);
        let _ = writeln!(output, "phases={}", self.phase_index);
        let _ = writeln!(output, "artifacts={}", self.expectations.len());
        let _ = writeln!(output, "crash_verified={}", self.crash_verified);
        let _ = writeln!(
            output,
            "finalization_verified={}",
            self.finalization_verified
        );
        let _ = writeln!(output, "state_sha256={state_hash}");
        let _ = writeln!(
            output,
            "total_file_bytes={}",
            accounting.map_or(0, |entry| entry.total_file_bytes)
        );
        let _ = writeln!(
            output,
            "durable_file_bytes={}",
            accounting.map_or(0, |entry| entry.durable_file_bytes)
        );
        let _ = writeln!(
            output,
            "peak_file_bytes={}",
            accounting.map_or(0, |entry| entry.peak_file_bytes)
        );
        let _ = writeln!(
            output,
            "volatile_file_bytes={}",
            accounting.map_or(0, |entry| entry.volatile_file_bytes)
        );
        let _ = writeln!(
            output,
            "file_inodes={}",
            accounting.map_or(0, |entry| entry.file_inodes)
        );
        let _ = writeln!(
            output,
            "open_handles={}",
            accounting.map_or(0, |entry| entry.open_handles)
        );
        let _ = writeln!(
            output,
            "short_writes={}",
            accounting.map_or(0, |entry| entry.short_writes)
        );
        let _ = writeln!(
            output,
            "injected_faults={}",
            accounting.map_or(0, |entry| entry.injected_faults)
        );
        let _ = writeln!(
            output,
            "crashes={}",
            accounting.map_or(0, |entry| entry.crashes)
        );
        let _ = writeln!(
            output,
            "history_dropped={}",
            accounting.map_or(0, |entry| entry.history_dropped)
        );
        for fault in &self.requested_faults {
            let _ = writeln!(
                output,
                "fault={} recovered=1 durable_after=1",
                fault.name()
            );
        }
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
