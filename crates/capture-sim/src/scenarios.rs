use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::clock::SimDuration;
use crate::kernel::{ActorId, MessageId, WakeId, WakeReason};
use crate::plan::{FaultSpec, FaultTarget, ScenarioId};
use crate::rng::{DetRng, RngDomain, RngStream, SimSeed};
use crate::runner::{MAX_RUN_OUTPUT_BYTES, ScenarioContext, SimulationError, SimulationEvent};
use crate::supervisor::{
    SupervisorFault, SupervisorReport, SupervisorSpec, run_supervisor_simulation,
};
use crate::trace::{RequestRejection, ResponseRejection, SupervisorTraceEvent, TraceEventKind};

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
const SUPERVISOR_FIRST_WAKE_NS: u64 = 50;
const SUPERVISOR_FINAL_WAKE_MIN_NS: u64 = 1_000;

pub(crate) struct SupervisorProcessSimulation {
    seed: SimSeed,
    report: Option<SupervisorReport>,
    first_wake: Option<WakeId>,
    final_wake: Option<WakeId>,
    faults_applied: u64,
    complete: bool,
}

impl SupervisorProcessSimulation {
    pub(crate) fn new(seed: SimSeed) -> Self {
        Self {
            seed,
            report: None,
            first_wake: None,
            final_wake: None,
            faults_applied: 0,
            complete: false,
        }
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
        let report = run_supervisor_simulation(&spec)
            .ok()
            .ok_or(SimulationError::Invariant { code: 1 })?;
        Self::emit_report(context, &report)?;
        let first_at =
            context.wake_at_after(SimDuration::from_nanoseconds(SUPERVISOR_FIRST_WAKE_NS))?;
        let first_wake = context.schedule_wake(
            SUPERVISOR_SCENARIO_ACTOR,
            first_at,
            WakeReason::SupervisorStep,
        )?;
        let final_delay = report.virtual_time_ns.max(SUPERVISOR_FINAL_WAKE_MIN_NS);
        let final_at = context.wake_at_after(SimDuration::from_nanoseconds(final_delay))?;
        let final_wake = context.schedule_wake(
            SUPERVISOR_SCENARIO_ACTOR,
            final_at,
            WakeReason::SupervisorDeadline,
        )?;
        self.first_wake = Some(first_wake);
        self.final_wake = Some(final_wake);
        self.report = Some(report);
        Ok(())
    }

    fn handle(
        &mut self,
        event: SimulationEvent,
        _context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        match event {
            SimulationEvent::Wake {
                wake_id,
                actor,
                reason,
                ..
            } => {
                if actor != SUPERVISOR_SCENARIO_ACTOR {
                    return Err(SimulationError::UnexpectedWake { actor, reason });
                }
                match reason {
                    WakeReason::SupervisorStep if self.first_wake == Some(wake_id) => {
                        self.first_wake = None;
                        Ok(())
                    }
                    WakeReason::SupervisorDeadline if self.final_wake == Some(wake_id) => {
                        self.final_wake = None;
                        self.complete = true;
                        Ok(())
                    }
                    _ => Err(SimulationError::UnexpectedWake { actor, reason }),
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
