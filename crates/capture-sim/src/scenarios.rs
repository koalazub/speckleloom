use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::clock::SimDuration;
use crate::kernel::{ActorId, MessageId, WakeId, WakeReason};
use crate::plan::ScenarioId;
use crate::rng::{DetRng, RngDomain, RngStream, SimSeed};
use crate::runner::{MAX_RUN_OUTPUT_BYTES, ScenarioContext, SimulationError, SimulationEvent};
use crate::trace::{RequestRejection, ResponseRejection, TraceEventKind};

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
