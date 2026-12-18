use std::collections::BTreeMap;

use crate::clock::SimDuration;
use crate::kernel::{ActorId, MessageId, WakeId, WakeReason};
use crate::plan::{FaultSpec, FaultTarget, ScenarioId, StorageFault};
use crate::rng::{DetRng, RngDomain, RngStream, SimSeed};
use crate::runner::{
    MAX_RUN_OUTPUT_BYTES, ScenarioContext, SimulationCause, SimulationError, SimulationEvent,
};
use crate::storage::{
    AppendOpen, ClipLimits, ClipMode, ClipRequest, DerivedMcapReservation, ExportDirectory,
    FaultOutcome, FaultPlan, FaultRule, FaultTrigger, FinalizationError, FinalizationErrorKind,
    FinalizationExpectation, FinalizationOracle, FinalizationProtocol, FinalizationStage,
    FinalizationViolation, IoErrorClass, McapChannel, McapRecording, PiezoSample, PiezoSpoolWriter,
    RawEvt3Recording, RrdArtifactWriter, RrdOpen, RrdReservation, SettingsDocument, SettingsStore,
    StagedRrdPublication, StorageAccounting, StorageError, StorageInvariantViolation,
    StorageLimits, StorageLimitsError, StorageResource, TruncateOpen, Vfs, VfsOperation, VfsPath,
    clip_temporary_path, encode_mcap_artifact, export_clip, piezo_spool_path, quarantine_artifact,
    raw_evidence_path, read_piezo_spool, recording_marker_paths, settings_temp_path,
    validate_mcap_path, validate_raw_path, validate_replay_index_path, validate_rrd_path,
    write_replay_index, write_rrd_artifact,
};
use crate::supervisor::{SupervisorFault, SupervisorReport, SupervisorRuntime, SupervisorSpec};
use crate::trace::{
    RequestRejection, ResponseRejection, StorageTraceEvent, StorageTraceOutcome, StorageTracePhase,
    SupervisorTraceEvent, TraceEventKind,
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

fn push_output_line(output: &mut String, arguments: std::fmt::Arguments<'_>) {
    output.push_str(&arguments.to_string());
    output.push('\n');
}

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
        push_output_line(&mut output, format_args!("capture-sim-output 1"));
        push_output_line(&mut output, format_args!("scenario=protocol_pipeline"));
        push_output_line(
            &mut output,
            format_args!("completed={}", self.client.completed.len()),
        );
        for completed in &self.client.completed {
            push_output_line(
                &mut output,
                format_args!(
                    "request sequence={} payload_bytes={} attempts={}",
                    completed.sequence, completed.payload_bytes, completed.attempts
                ),
            );
        }
        push_output_line(
            &mut output,
            format_args!(
                "client_duplicate_rejections={}",
                self.client.duplicate_rejections
            ),
        );
        push_output_line(
            &mut output,
            format_args!(
                "client_unknown_rejections={}",
                self.client.unknown_rejections
            ),
        );
        push_output_line(
            &mut output,
            format_args!(
                "server_rejections={}",
                self.server.rejected_requests
            ),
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
    machine: Option<SupervisorRuntime>,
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
            .and_then(|machine| machine.next_wake_deadline_ns());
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
        let report = machine
            .finish()
            .map_err(|error| SimulationError::SupervisorOracle { error })?;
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
        let machine = match SupervisorRuntime::prepare(spec) {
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
        push_output_line(&mut output, format_args!("capture-sim-output 1"));
        push_output_line(&mut output, format_args!("scenario=supervisor_process"));
        push_output_line(
            &mut output,
            format_args!("seed={}", report.seed.value()),
        );
        push_output_line(
            &mut output,
            format_args!("fault={}", report.fault.name()),
        );
        push_output_line(
            &mut output,
            format_args!("faults_applied={}", self.faults_applied),
        );
        push_output_line(
            &mut output,
            format_args!("outcome={}", report.outcome.name()),
        );
        push_output_line(
            &mut output,
            format_args!("report_steps={}", report.steps),
        );
        push_output_line(
            &mut output,
            format_args!("virtual_time_ns={}", report.virtual_time_ns),
        );
        push_output_line(
            &mut output,
            format_args!("protocol_failures={}", report.protocol_failures),
        );
        push_output_line(
            &mut output,
            format_args!("stale_rejections={}", report.stale_rejections),
        );
        push_output_line(
            &mut output,
            format_args!(
                "duplicate_rejections={}",
                report.duplicate_rejections
            ),
        );
        push_output_line(
            &mut output,
            format_args!("wake_signals={}", report.wake_signals),
        );
        push_output_line(
            &mut output,
            format_args!("wake_takes={}", report.wake_takes),
        );
        push_output_line(
            &mut output,
            format_args!("notifications={}", report.notifications),
        );
        push_output_line(
            &mut output,
            format_args!("stdout_peak_bytes={}", report.stdout_peak_bytes),
        );
        push_output_line(
            &mut output,
            format_args!(
                "stdout_rejected_bytes={}",
                report.stdout_rejected_bytes
            ),
        );
        push_output_line(
            &mut output,
            format_args!("stderr_bytes={}", report.stderr_bytes),
        );
        push_output_line(
            &mut output,
            format_args!("stderr_dropped={}", report.stderr_dropped),
        );
        push_output_line(
            &mut output,
            format_args!("process_reaped={}", report.process_reaped),
        );
        push_output_line(
            &mut output,
            format_args!("poisoned={}", report.poisoned),
        );
        push_output_line(
            &mut output,
            format_args!(
                "slow_consumer_latched={}",
                report.slow_consumer_latched
            ),
        );
        push_output_line(
            &mut output,
            format_args!("cleanup_escalations={}", report.cleanup_escalations),
        );
        let stages = report
            .cleanup_stages
            .iter()
            .map(|stage| stage.label())
            .collect::<Vec<_>>()
            .join(",");
        push_output_line(
            &mut output,
            format_args!("cleanup_stages={stages}"),
        );
        push_output_line(
            &mut output,
            format_args!(
                "cleanup_effects={}",
                report.cleanup_effects.join(",")
            ),
        );
        push_output_line(
            &mut output,
            format_args!("commands={}", report.commands.len()),
        );
        for command in &report.commands {
            let label = match command.result {
                Some(Ok(())) => "ok",
                Some(Err(error)) => error.name(),
                None => "unresolved",
            };
            push_output_line(
                &mut output,
                format_args!(
                    "command sequence={} kind={} result={label}",
                    command.sequence,
                    command.kind.label()
                ),
            );
        }
        push_output_line(
            &mut output,
            format_args!("session_errors={}", report.session_errors.len()),
        );
        for error in &report.session_errors {
            push_output_line(
                &mut output,
                format_args!("session_error={error}"),
            );
        }
        push_output_line(
            &mut output,
            format_args!("report_trace_hash={}", report.trace_hash),
        );
        push_output_line(
            &mut output,
            format_args!("report_output_hash={}", report.output_hash),
        );
        push_output_line(
            &mut output,
            format_args!("report_trace_entries={}", report.trace.len()),
        );
        for entry in &report.trace {
            push_output_line(
                &mut output,
                format_args!("report_trace={entry}"),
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

const STORAGE_ACTOR: ActorId = ActorId::new(701);
const STORAGE_STEP_BASE_NS: u64 = 4_000;
const STORAGE_STEP_JITTER_NS: u64 = 4_000;
const KNOWN_GOOD: &[u8] = b"known-good";
const SOURCE_MUTATION: &[u8] = b"mutation";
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
        Err(source) => Err(SimulationError::InvariantSource {
            code: 1_101,
            source: SimulationCause::Path(source),
        }),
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
        Err(source) => Err(SimulationError::InvariantSource {
            code: 1_102,
            source: SimulationCause::FaultPlan(source),
        }),
    }
}

fn storage_rule(
    operation: VfsOperation,
    path: Option<VfsPath>,
    occurrence: u32,
    outcome: FaultOutcome,
) -> FaultRule {
    FaultRule {
        trigger: FaultTrigger::Operation {
            operation,
            path,
            occurrence,
        },
        outcome,
    }
}

fn write_durable_file(vfs: &mut Vfs, path: &VfsPath, bytes: &[u8]) -> Result<(), SimulationError> {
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
    vfs.write_all(handle, SOURCE_MUTATION)
        .map_err(|error| FinalizationError::storage(FinalizationStage::WriteArtifact, error))?;
    vfs.flush(handle)
        .map_err(|error| FinalizationError::storage(FinalizationStage::FlushArtifact, error))?;
    vfs.sync_file(handle)
        .map_err(|error| FinalizationError::storage(FinalizationStage::SyncArtifact, error))?;
    vfs.close(handle)
        .map_err(|error| FinalizationError::storage(FinalizationStage::CloseArtifact, error))?;
    Ok(())
}

fn write_pressure_file(vfs: &mut Vfs, path: &VfsPath, bytes: u64) -> Result<(), SimulationError> {
    let handle = vfs.create_new_file(path).map_err(storage_failure)?;
    let pattern = [0x5a_u8; 4096];
    let mut remaining = bytes;
    while remaining > 0 {
        let chunk = remaining.min(pattern.len() as u64) as usize;
        let Some(slice) = pattern.as_slice().get(..chunk) else {
            return Err(SimulationError::Invariant { code: 1_106 });
        };
        vfs.write_all(handle, slice).map_err(storage_failure)?;
        remaining = remaining.saturating_sub(chunk as u64);
    }
    vfs.flush(handle).map_err(storage_failure)?;
    vfs.sync_file(handle).map_err(storage_failure)?;
    vfs.close(handle).map_err(storage_failure)?;
    Ok(())
}

fn press_capacity(
    vfs: &mut Vfs,
    directory: &VfsPath,
    remaining_free: u64,
) -> Result<Vec<VfsPath>, SimulationError> {
    let limits = vfs.limits();
    let used = vfs.accounting().total_file_bytes;
    let target = limits.capacity_bytes.saturating_sub(remaining_free);
    let mut remaining = target.saturating_sub(used);
    let mut paths = Vec::new();
    let mut index = 0_u32;
    while remaining > 0 {
        let chunk = remaining.min(limits.max_file_bytes);
        let name = format!("pressure-{index}.bin");
        let path = match directory.join(&name) {
            Ok(path) => path,
            Err(_) => return Err(SimulationError::Invariant { code: 1_105 }),
        };
        write_pressure_file(vfs, &path, chunk)?;
        paths.push(path);
        remaining = remaining.saturating_sub(chunk);
        index = index.saturating_add(1);
    }
    Ok(paths)
}

fn sync_existing_durable(vfs: &mut Vfs, path: &VfsPath) -> Result<(), SimulationError> {
    let handle = vfs
        .open_append_file(path, AppendOpen::Existing)
        .map_err(storage_failure)?;
    vfs.flush(handle).map_err(storage_failure)?;
    vfs.sync_file(handle).map_err(storage_failure)?;
    vfs.close(handle).map_err(storage_failure)?;
    Ok(())
}

fn verify_durable_expectations(
    vfs: &Vfs,
    expectations: &[FinalizationExpectation],
) -> Result<u64, SimulationError> {
    for expectation in expectations {
        verify_expectation(vfs, expectation)?;
    }
    vfs.verify_invariants().map_err(storage_invariant)?;
    Ok(expectations.len() as u64)
}

pub(crate) struct StorageSimulation {
    seed: SimSeed,
    rng: DetRng,
    vfs: Option<Vfs>,
    requested_faults: Vec<StorageFault>,
    handled_faults: Vec<StorageFault>,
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
            handled_faults: Vec::new(),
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

    fn fault_requested(&self, fault: StorageFault) -> bool {
        self.requested_faults.contains(&fault)
    }

    fn phase_outcome(&self, fault: StorageFault) -> StorageTraceOutcome {
        if self.handled_faults.contains(&fault) {
            StorageTraceOutcome::Recovered
        } else {
            StorageTraceOutcome::Completed
        }
    }

    fn record_fault_recovered(
        &mut self,
        fault: StorageFault,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        if !self.fault_requested(fault) || self.handled_faults.contains(&fault) {
            return Err(SimulationError::Invariant { code: 1_104 });
        }
        {
            let vfs = self
                .vfs
                .as_ref()
                .ok_or(SimulationError::Invariant { code: 1_105 })?;
            verify_durable_expectations(vfs, &self.expectations)?;
        }
        self.handled_faults.push(fault);
        self.faults_verified = self.faults_verified.saturating_add(1);
        storage_event(
            context,
            StorageTraceEvent::Fault {
                fault,
                injected: true,
                recovered: true,
                durable_after: true,
            },
        )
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

    fn phase_prepare(&mut self, context: &mut ScenarioContext<'_>) -> Result<(), SimulationError> {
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
            let clip_source = storage_path("clips/clip-source.mcap")?;
            let source_bytes =
                encode_mcap_artifact(&[(McapChannel::Events, 100, b"source-events")]);
            write_durable_file(vfs, &source, &source_bytes)?;
            write_durable_file(vfs, &clip_source, &source_bytes)?;
            vfs.sync_dir(&clips).map_err(storage_failure)?;
            (source_bytes.len() as u64).saturating_mul(2)
        };
        record_storage_phase(
            context,
            StorageTracePhase::Prepare,
            StorageTraceOutcome::Completed,
            bytes,
            2,
        )
    }

    fn phase_raw_evt3(&mut self, context: &mut ScenarioContext<'_>) -> Result<(), SimulationError> {
        let mut payload_a = [0_u8; 8];
        let mut payload_b = [0_u8; 6];
        self.rng.fill_bytes(&mut payload_a);
        self.rng.fill_bytes(&mut payload_b);
        let seed = self.seed.value();
        let crash_before = self.fault_requested(StorageFault::CrashBeforeSync);
        let (bytes, entries, expectation) = {
            let vfs = self
                .vfs
                .as_mut()
                .ok_or(SimulationError::Invariant { code: 902 })?;
            let recording_path = storage_path("rec/trial.mcap")?;
            let rec = storage_path("rec")?;
            let expected_raw_path =
                raw_evidence_path(&recording_path).map_err(finalization_failure)?;
            if crash_before {
                let plan = storage_fault_plan(vec![storage_rule(
                    VfsOperation::SyncFile,
                    Some(expected_raw_path.clone()),
                    3,
                    FaultOutcome::CrashBefore,
                )])?;
                vfs.set_fault_plan(plan);
                let mut recording = RawEvt3Recording::create(
                    vfs,
                    &recording_path,
                    1_000 + seed % 1_000,
                    1_280,
                    720,
                )
                .map_err(finalization_failure)?;
                recording
                    .admit_block(vfs, 2_000 + seed % 1_000, 500, &payload_a)
                    .map_err(finalization_failure)?;
                recording
                    .admit_block(vfs, 2_001 + seed % 1_000, 600, &payload_b)
                    .map_err(finalization_failure)?;
                let error = match recording.finish(vfs, 3_000 + seed % 1_000) {
                    Err(error) => error,
                    Ok(_) => return Err(SimulationError::Invariant { code: 1_401 }),
                };
                storage_check(
                    error.stage == FinalizationStage::SyncArtifact
                        && matches!(
                            &error.cause,
                            Some(StorageError::Crashed {
                                operation: VfsOperation::SyncFile,
                                ..
                            })
                        ),
                    1_402,
                )?;
                vfs.set_fault_plan(FaultPlan::empty());
                let accounting = vfs.verify_invariants().map_err(storage_invariant)?;
                storage_check(
                    accounting.crashes >= 1
                        && accounting.injected_faults >= 1
                        && accounting.open_handles == 0,
                    1_403,
                )?;
                if vfs.symlink_metadata(&expected_raw_path).is_ok() {
                    vfs.remove_file(&expected_raw_path)
                        .map_err(storage_failure)?;
                }
                vfs.sync_dir(&rec).map_err(storage_failure)?;
            } else {
                vfs.set_fault_plan(FaultPlan::empty());
            }
            let mut recording =
                RawEvt3Recording::create(vfs, &recording_path, 1_000 + seed % 1_000, 1_280, 720)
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
        if crash_before {
            self.record_fault_recovered(StorageFault::CrashBeforeSync, context)?;
        }
        record_storage_phase(
            context,
            StorageTracePhase::RawEvt3,
            self.phase_outcome(StorageFault::CrashBeforeSync),
            bytes,
            entries,
        )
    }

    fn phase_mcap_recording(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let seed = self.seed.value();
        let io_fault = self.fault_requested(StorageFault::IoError);
        let (bytes, entries, expectation) = {
            let vfs = self
                .vfs
                .as_mut()
                .ok_or(SimulationError::Invariant { code: 903 })?;
            let path = storage_path("rec/session.mcap")?;
            let marker_paths = recording_marker_paths(&path).map_err(finalization_failure)?;
            if io_fault {
                let plan = storage_fault_plan(vec![storage_rule(
                    VfsOperation::Write,
                    Some(path.clone()),
                    2,
                    FaultOutcome::IoError {
                        class: IoErrorClass::Uncategorized,
                    },
                )])?;
                vfs.set_fault_plan(plan);
                let mut recording =
                    McapRecording::create(vfs, &path).map_err(finalization_failure)?;
                let error = match recording.append_record(
                    vfs,
                    McapChannel::Events,
                    1_000 + seed % 1_000,
                    b"events",
                ) {
                    Err(error) => error,
                    Ok(()) => return Err(SimulationError::Invariant { code: 1_411 }),
                };
                storage_check(
                    error.stage == FinalizationStage::WriteArtifact
                        && matches!(
                            &error.cause,
                            Some(StorageError::Io {
                                operation: VfsOperation::Write,
                                class: IoErrorClass::Uncategorized,
                                ..
                            })
                        ),
                    1_412,
                )?;
                recording.discard(vfs).map_err(finalization_failure)?;
                vfs.set_fault_plan(FaultPlan::empty());
                storage_check(
                    vfs.symlink_metadata(&path).is_err()
                        && vfs.symlink_metadata(&marker_paths.marker).is_err()
                        && vfs.symlink_metadata(&marker_paths.recovery).is_err(),
                    1_413,
                )?;
            } else {
                vfs.set_fault_plan(FaultPlan::empty());
            }
            let mut recording = McapRecording::create(vfs, &path).map_err(finalization_failure)?;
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
        if io_fault {
            self.record_fault_recovered(StorageFault::IoError, context)?;
        }
        record_storage_phase(
            context,
            StorageTracePhase::McapRecording,
            self.phase_outcome(StorageFault::IoError),
            bytes,
            entries,
        )
    }

    fn phase_derived_mcap(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let no_space = self.fault_requested(StorageFault::NoSpace);
        let (bytes, expectation) = {
            let vfs = self
                .vfs
                .as_mut()
                .ok_or(SimulationError::Invariant { code: 904 })?;
            let path = storage_path("out/derived.mcap")?;
            let out = storage_path("out")?;
            if no_space {
                let (reservation, handle) =
                    DerivedMcapReservation::reserve(vfs, &path).map_err(finalization_failure)?;
                let marker = reservation.marker().clone();
                let fillers = press_capacity(vfs, &out, 3)?;
                let error = match vfs.write_all(handle, b"derived") {
                    Err(error) => error,
                    Ok(()) => return Err(SimulationError::Invariant { code: 1_421 }),
                };
                storage_check(
                    matches!(
                        &error,
                        StorageError::NoSpace {
                            operation: VfsOperation::Write,
                            resource: StorageResource::DeviceBytes,
                            ..
                        }
                    ),
                    1_422,
                )?;
                vfs.close(handle).map_err(storage_failure)?;
                reservation.release(vfs).map_err(finalization_failure)?;
                for filler in &fillers {
                    vfs.remove_file(filler).map_err(storage_failure)?;
                }
                vfs.sync_dir(&out).map_err(storage_failure)?;
                storage_check(
                    vfs.symlink_metadata(&path).is_err() && vfs.symlink_metadata(&marker).is_err(),
                    1_423,
                )?;
                let accounting = vfs.verify_invariants().map_err(storage_invariant)?;
                storage_check(accounting.open_handles == 0, 1_424)?;
            }
            vfs.set_fault_plan(FaultPlan::empty());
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
        if no_space {
            self.record_fault_recovered(StorageFault::NoSpace, context)?;
        }
        record_storage_phase(
            context,
            StorageTracePhase::DerivedMcap,
            self.phase_outcome(StorageFault::NoSpace),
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
            let receipt = write_rrd_artifact(vfs, &destination, b"rrd-payload", RrdOpen::Existing)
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
        let marker_cleanup = self.fault_requested(StorageFault::MarkerCleanupFailure);
        let (bytes, expectation) = {
            let vfs = self
                .vfs
                .as_mut()
                .ok_or(SimulationError::Invariant { code: 906 })?;
            let destination = storage_path("out/staged.rrd")?;
            let staging = storage_path("out/.prophesee-rrd-sim")?;
            let out = storage_path("out")?;
            vfs.set_fault_plan(FaultPlan::empty());
            let mut publication = StagedRrdPublication::create(vfs, &destination, &staging, 1_024)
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
            let bytes = if marker_cleanup {
                let plan = storage_fault_plan(vec![storage_rule(
                    VfsOperation::RemoveFile,
                    Some(marker.clone()),
                    1,
                    FaultOutcome::IoError {
                        class: IoErrorClass::PermissionDenied,
                    },
                )])?;
                vfs.set_fault_plan(plan);
                let error = match publication.commit(vfs) {
                    Err(error) => error,
                    Ok(_) => return Err(SimulationError::Invariant { code: 1_431 }),
                };
                storage_check(
                    error.stage == FinalizationStage::RemoveMarker
                        && error.publication_incomplete
                        && matches!(
                            &error.cause,
                            Some(StorageError::Io {
                                operation: VfsOperation::RemoveFile,
                                class: IoErrorClass::PermissionDenied,
                                ..
                            })
                        ),
                    1_432,
                )?;
                storage_check(
                    vfs.symlink_metadata(&marker).is_ok()
                        && vfs.symlink_metadata(&recovery).is_ok()
                        && vfs.same_file(&marker, &recovery) == Ok(true)
                        && vfs.same_file(&staged, &destination) == Ok(true),
                    1_433,
                )?;
                vfs.set_fault_plan(FaultPlan::empty());
                publication.commit(vfs).map_err(finalization_failure)?
            } else {
                publication.commit(vfs).map_err(finalization_failure)?
            };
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
        if marker_cleanup {
            self.record_fault_recovered(StorageFault::MarkerCleanupFailure, context)?;
        }
        record_storage_phase(
            context,
            StorageTracePhase::StagedRrd,
            self.phase_outcome(StorageFault::MarkerCleanupFailure),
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
        let short_write = self.fault_requested(StorageFault::ShortWrite);
        let (bytes, entries, expectation) = {
            let vfs = self
                .vfs
                .as_mut()
                .ok_or(SimulationError::Invariant { code: 908 })?;
            let recording = storage_path("rec/session.mcap")?;
            let rec = storage_path("rec")?;
            let spool_path = piezo_spool_path(&recording).map_err(finalization_failure)?;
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
            if short_write {
                let plan = storage_fault_plan(vec![storage_rule(
                    VfsOperation::Write,
                    Some(spool_path.clone()),
                    1,
                    FaultOutcome::ShortWrite { accepted_bytes: 3 },
                )])?;
                vfs.set_fault_plan(plan);
                let mut writer =
                    PiezoSpoolWriter::create_new(vfs, &recording).map_err(finalization_failure)?;
                let error = match writer.append_batch(vfs, &samples) {
                    Err(error) => error,
                    Ok(()) => return Err(SimulationError::Invariant { code: 1_441 }),
                };
                storage_check(
                    matches!(
                        &error.cause,
                        Some(StorageError::ShortWrite {
                            operation: VfsOperation::Write,
                            requested_bytes: 4,
                            written_bytes: 3,
                            ..
                        })
                    ),
                    1_442,
                )?;
                let partial_bytes = vfs
                    .file_bytes(&spool_path)
                    .map_err(storage_failure)?
                    .to_vec();
                storage_check(partial_bytes.len() == 3, 1_443)?;
                writer.preserve(vfs).map_err(finalization_failure)?;
                sync_existing_durable(vfs, &spool_path)?;
                let quarantine = storage_path("rec/session.mcap.piezo.partial.quarantine")?;
                quarantine_artifact(vfs, &spool_path, &quarantine).map_err(finalization_failure)?;
                storage_check(vfs.symlink_metadata(&spool_path).is_err(), 1_444)?;
                storage_check(
                    vfs.file_bytes(&quarantine).map_err(storage_failure)?
                        == partial_bytes.as_slice(),
                    1_445,
                )?;
                let metadata = vfs.metadata(&quarantine).map_err(storage_failure)?;
                storage_check(
                    metadata.durable_bytes == partial_bytes.len() as u64
                        && vfs.durable_path_reachable(&quarantine),
                    1_446,
                )?;
                vfs.set_fault_plan(FaultPlan::empty());
            } else {
                vfs.set_fault_plan(FaultPlan::empty());
            }
            let mut writer =
                PiezoSpoolWriter::create_new(vfs, &recording).map_err(finalization_failure)?;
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
            let expectation =
                FinalizationExpectation::new(FinalizationProtocol::PiezoSpool, &receipt.path);
            verify_expectation(vfs, &expectation)?;
            (receipt.file_bytes, receipt.records, expectation)
        };
        self.expectations.push(expectation);
        if short_write {
            self.record_fault_recovered(StorageFault::ShortWrite, context)?;
        }
        record_storage_phase(
            context,
            StorageTracePhase::PiezoSpool,
            self.phase_outcome(StorageFault::ShortWrite),
            bytes,
            entries,
        )
    }

    fn phase_settings(&mut self, context: &mut ScenarioContext<'_>) -> Result<(), SimulationError> {
        let name = format!("settings-{}.conf", self.seed.value() % 11);
        let crash_after = self.fault_requested(StorageFault::CrashAfterSync);
        let path = storage_path(&name)?;
        let (bytes, expectation) = {
            let vfs = self
                .vfs
                .as_mut()
                .ok_or(SimulationError::Invariant { code: 909 })?;
            let mut store = SettingsStore::new(&path, 7);
            let first = SettingsDocument::parse(b"output_dir=/tmp/events\naccumulation_ms=50\n")
                .map_err(finalization_failure)?;
            vfs.set_fault_plan(FaultPlan::empty());
            store.save(vfs, &first).map_err(finalization_failure)?;
            let second = SettingsDocument::parse(b"output_dir=/tmp/second\n")
                .map_err(finalization_failure)?;
            if crash_after {
                let temp = settings_temp_path(&path, 7, 1).map_err(finalization_failure)?;
                let plan = storage_fault_plan(vec![storage_rule(
                    VfsOperation::SyncFile,
                    Some(temp.clone()),
                    1,
                    FaultOutcome::CrashAfter,
                )])?;
                vfs.set_fault_plan(plan);
                let error = match store.save(vfs, &second) {
                    Err(error) => error,
                    Ok(_) => return Err(SimulationError::Invariant { code: 1_451 }),
                };
                storage_check(
                    error.stage == FinalizationStage::CloseArtifact
                        && matches!(&error.cause, Some(StorageError::InvalidHandle { .. })),
                    1_452,
                )?;
                storage_check(
                    vfs.file_bytes(&path).map_err(storage_failure)? == first.bytes(),
                    1_453,
                )?;
                storage_check(vfs.symlink_metadata(&temp).is_err(), 1_454)?;
                let accounting = vfs.verify_invariants().map_err(storage_invariant)?;
                storage_check(
                    accounting.crashes >= 1 && accounting.open_handles == 0,
                    1_455,
                )?;
                vfs.set_fault_plan(FaultPlan::empty());
            }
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
            let expectation = FinalizationExpectation::new(FinalizationProtocol::Settings, &path)
                .with_staging(&recovered.temporary);
            verify_expectation(vfs, &expectation)?;
            (recovered.bytes_written, expectation)
        };
        self.expectations.push(expectation);
        if crash_after {
            self.record_fault_recovered(StorageFault::CrashAfterSync, context)?;
        }
        record_storage_phase(
            context,
            StorageTracePhase::Settings,
            self.phase_outcome(StorageFault::CrashAfterSync),
            bytes,
            1,
        )
    }

    fn phase_replay_index(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let stale = self.fault_requested(StorageFault::StaleCorruptArtifact);
        let (bytes, expectation) = {
            let vfs = self
                .vfs
                .as_mut()
                .ok_or(SimulationError::Invariant { code: 910 })?;
            let source = storage_path("clips/source.mcap")?;
            let output = storage_path("clips/source.idx")?;
            let clips = storage_path("clips")?;
            vfs.set_fault_plan(FaultPlan::empty());
            if stale {
                let corrupt: &[u8] = b"stale-corrupt-index";
                write_durable_file(vfs, &output, corrupt)?;
                vfs.sync_dir(&clips).map_err(storage_failure)?;
                let validation_failed = match validate_replay_index_path(vfs, &output) {
                    Err(error) => matches!(&error.kind, FinalizationErrorKind::Validation(_)),
                    Ok(_) => false,
                };
                storage_check(validation_failed, 1_461)?;
                let existing_quarantine = storage_path("clips/source.idx.quarantine")?;
                let preserved: &[u8] = b"earlier-quarantine";
                write_durable_file(vfs, &existing_quarantine, preserved)?;
                vfs.sync_dir(&clips).map_err(storage_failure)?;
                let collision = match quarantine_artifact(vfs, &output, &existing_quarantine) {
                    Err(error) => error.kind == FinalizationErrorKind::DestinationExists,
                    Ok(()) => false,
                };
                storage_check(collision, 1_462)?;
                storage_check(
                    vfs.file_bytes(&output).map_err(storage_failure)? == corrupt
                        && vfs
                            .file_bytes(&existing_quarantine)
                            .map_err(storage_failure)?
                            == preserved,
                    1_463,
                )?;
                let stale_quarantine = storage_path("clips/source.idx.stale.quarantine")?;
                quarantine_artifact(vfs, &output, &stale_quarantine)
                    .map_err(finalization_failure)?;
                storage_check(vfs.symlink_metadata(&output).is_err(), 1_464)?;
                storage_check(
                    vfs.file_bytes(&stale_quarantine).map_err(storage_failure)? == corrupt,
                    1_465,
                )?;
                storage_check(
                    vfs.file_bytes(&existing_quarantine)
                        .map_err(storage_failure)?
                        == preserved,
                    1_466,
                )?;
                let metadata = vfs.metadata(&stale_quarantine).map_err(storage_failure)?;
                storage_check(
                    metadata.durable_bytes == corrupt.len() as u64
                        && vfs.durable_path_reachable(&stale_quarantine)
                        && vfs.durable_path_reachable(&existing_quarantine),
                    1_467,
                )?;
            }
            let receipt =
                write_replay_index(vfs, &source, &output, b"index-payload", |_vfs| Ok(()))
                    .map_err(finalization_failure)?;
            validate_replay_index_path(vfs, &output).map_err(finalization_failure)?;
            let expectation =
                FinalizationExpectation::new(FinalizationProtocol::ReplayIndex, &output);
            verify_expectation(vfs, &expectation)?;
            (receipt.summary.file_bytes, expectation)
        };
        self.expectations.push(expectation);
        if stale {
            self.record_fault_recovered(StorageFault::StaleCorruptArtifact, context)?;
        }
        record_storage_phase(
            context,
            StorageTracePhase::ReplayIndex,
            self.phase_outcome(StorageFault::StaleCorruptArtifact),
            bytes,
            1,
        )
    }

    fn phase_clip_export(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let temporary_seed = self.seed.value() % 100;
        let mutation = self.fault_requested(StorageFault::SourceMutation);
        let (bytes, expectation) = {
            let vfs = self
                .vfs
                .as_mut()
                .ok_or(SimulationError::Invariant { code: 911 })?;
            let source = storage_path("clips/clip-source.mcap")?;
            let output = storage_path("clips/out.mcap")?;
            let clips = storage_path("clips")?;
            let temporary =
                clip_temporary_path(&output, 42, temporary_seed).map_err(finalization_failure)?;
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
            vfs.set_fault_plan(FaultPlan::empty());
            if mutation {
                let source_before = vfs.file_bytes(&source).map_err(storage_failure)?.to_vec();
                let error = match export_clip(
                    vfs,
                    &source,
                    &output,
                    &temporary,
                    &request,
                    &payload,
                    |vfs| append_mutation(vfs, &source),
                ) {
                    Err(error) => error,
                    Ok(_) => return Err(SimulationError::Invariant { code: 1_471 }),
                };
                storage_check(
                    matches!(
                        &error.kind,
                        FinalizationErrorKind::SourceChanged { path, .. } if path == &source
                    ),
                    1_472,
                )?;
                storage_check(
                    vfs.symlink_metadata(&output).is_err()
                        && vfs.symlink_metadata(&temporary).is_err(),
                    1_473,
                )?;
                let mutated_len = vfs.file_bytes(&source).map_err(storage_failure)?.len();
                storage_check(
                    mutated_len == source_before.len() + SOURCE_MUTATION.len(),
                    1_474,
                )?;
                let handle = vfs
                    .open_append_file(&source, AppendOpen::Existing)
                    .map_err(storage_failure)?;
                vfs.truncate_tail(handle, SOURCE_MUTATION.len() as u64)
                    .map_err(storage_failure)?;
                vfs.flush(handle).map_err(storage_failure)?;
                vfs.sync_file(handle).map_err(storage_failure)?;
                vfs.close(handle).map_err(storage_failure)?;
                vfs.sync_dir(&clips).map_err(storage_failure)?;
                storage_check(
                    vfs.file_bytes(&source).map_err(storage_failure)? == source_before.as_slice(),
                    1_475,
                )?;
            }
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
        if mutation {
            self.record_fault_recovered(StorageFault::SourceMutation, context)?;
        }
        record_storage_phase(
            context,
            StorageTracePhase::ClipExport,
            self.phase_outcome(StorageFault::SourceMutation),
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
        let stale = self.fault_requested(StorageFault::StaleCorruptArtifact);
        let short_write = self.fault_requested(StorageFault::ShortWrite);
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
            if short_write {
                let quarantine = storage_path("rec/session.mcap.piezo.partial.quarantine")?;
                let bytes = vfs.file_bytes(&quarantine).map_err(storage_failure)?;
                storage_check(bytes.len() == 3, 1_335)?;
                let metadata = vfs.metadata(&quarantine).map_err(storage_failure)?;
                storage_check(
                    metadata.durable_bytes == 3 && vfs.durable_path_reachable(&quarantine),
                    1_336,
                )?;
            }
            if stale {
                let older = storage_path("clips/source.idx.quarantine")?;
                let stale_quarantine = storage_path("clips/source.idx.stale.quarantine")?;
                let older_bytes: &[u8] = b"earlier-quarantine";
                let stale_bytes: &[u8] = b"stale-corrupt-index";
                storage_check(
                    vfs.file_bytes(&older).map_err(storage_failure)? == older_bytes
                        && vfs.file_bytes(&stale_quarantine).map_err(storage_failure)?
                            == stale_bytes,
                    1_337,
                )?;
                let metadata = vfs.metadata(&stale_quarantine).map_err(storage_failure)?;
                storage_check(
                    metadata.durable_bytes == stale_bytes.len() as u64
                        && vfs.durable_path_reachable(&stale_quarantine)
                        && vfs.durable_path_reachable(&older),
                    1_338,
                )?;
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
            storage_check(
                self.faults_verified == 0 && self.handled_faults.is_empty(),
                1_481,
            )?;
            return record_storage_phase(
                context,
                StorageTracePhase::StorageFault,
                StorageTraceOutcome::NotRequested,
                0,
                0,
            );
        }
        storage_check(
            self.handled_faults.len() == faults.len()
                && self.faults_verified == faults.len() as u64,
            1_482,
        )?;
        for fault in &faults {
            storage_check(self.handled_faults.contains(fault), 1_483)?;
        }
        {
            let vfs = self
                .vfs
                .as_ref()
                .ok_or(SimulationError::Invariant { code: 915 })?;
            verify_durable_expectations(vfs, &self.expectations)?;
        }
        let entries = self.faults_verified;
        record_storage_phase(
            context,
            StorageTracePhase::StorageFault,
            StorageTraceOutcome::Recovered,
            0,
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
        self.state_hash = self.vfs.as_ref().map(|vfs| vfs.state_hash().to_hex());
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

    fn phase_finalize(&mut self, context: &mut ScenarioContext<'_>) -> Result<(), SimulationError> {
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
        let state_hash = match &self.state_hash {
            Some(hash) => hash.clone(),
            None => match self.vfs.as_ref() {
                Some(vfs) => vfs.state_hash().to_hex(),
                None => String::new(),
            },
        };
        let mut output = String::new();
        push_output_line(&mut output, format_args!("capture-sim-output 1"));
        push_output_line(&mut output, format_args!("scenario=storage_lifecycle"));
        push_output_line(
            &mut output,
            format_args!("seed={}", self.seed.value()),
        );
        push_output_line(
            &mut output,
            format_args!("faults_applied={}", self.faults_applied),
        );
        push_output_line(
            &mut output,
            format_args!("faults_verified={}", self.faults_verified),
        );
        push_output_line(
            &mut output,
            format_args!("phases={}", self.phase_index),
        );
        push_output_line(
            &mut output,
            format_args!("artifacts={}", self.expectations.len()),
        );
        push_output_line(
            &mut output,
            format_args!("crash_verified={}", self.crash_verified),
        );
        push_output_line(
            &mut output,
            format_args!(
                "finalization_verified={}",
                self.finalization_verified
            ),
        );
        push_output_line(
            &mut output,
            format_args!("state_sha256={state_hash}"),
        );
        push_output_line(
            &mut output,
            format_args!(
                "total_file_bytes={}",
                accounting.map_or(0, |entry| entry.total_file_bytes)
            ),
        );
        push_output_line(
            &mut output,
            format_args!(
                "durable_file_bytes={}",
                accounting.map_or(0, |entry| entry.durable_file_bytes)
            ),
        );
        push_output_line(
            &mut output,
            format_args!(
                "peak_file_bytes={}",
                accounting.map_or(0, |entry| entry.peak_file_bytes)
            ),
        );
        push_output_line(
            &mut output,
            format_args!(
                "volatile_file_bytes={}",
                accounting.map_or(0, |entry| entry.volatile_file_bytes)
            ),
        );
        push_output_line(
            &mut output,
            format_args!(
                "file_inodes={}",
                accounting.map_or(0, |entry| entry.file_inodes)
            ),
        );
        push_output_line(
            &mut output,
            format_args!(
                "open_handles={}",
                accounting.map_or(0, |entry| entry.open_handles)
            ),
        );
        push_output_line(
            &mut output,
            format_args!(
                "short_writes={}",
                accounting.map_or(0, |entry| entry.short_writes)
            ),
        );
        push_output_line(
            &mut output,
            format_args!(
                "injected_faults={}",
                accounting.map_or(0, |entry| entry.injected_faults)
            ),
        );
        push_output_line(
            &mut output,
            format_args!(
                "crashes={}",
                accounting.map_or(0, |entry| entry.crashes)
            ),
        );
        push_output_line(
            &mut output,
            format_args!(
                "history_dropped={}",
                accounting.map_or(0, |entry| entry.history_dropped)
            ),
        );
        for fault in &self.requested_faults {
            push_output_line(
                &mut output,
                format_args!("fault={} recovered=1 durable_after=1", fault.name()),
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
