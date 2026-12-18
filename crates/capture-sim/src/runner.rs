use std::collections::BTreeMap;
use std::fmt;

use app_service_core::RecordingError;
use capture_protocol_core::ProtocolError;
use native_acquisition::{
    AcquisitionFailure, CameraAmbiguityResolutionError, CameraConfigurationSubmissionError,
    CameraDiscoveryError, ConfigurationError, FailureCategory, HotPixelGeometryError,
    LedgerViolation, PreviewFailure, QueueError, RecordingConfigurationError,
    RecordingStartFailure, RecordingStorageError,
};
use native_stream_types::SensorGeometryError;

use crate::clock::{SimClock, SimDuration, SimTime, WakeAt};
use crate::digest::{ConfigHash, OutputHash, sha256};
use crate::kernel::{
    ActorId, KernelCounters, KernelError, MessageId, SimKernel, WakeId, WakeReason,
};
use crate::oracles::{
    OracleContext, OracleExecution, OracleFailure, OracleRegistry, SimulationStatus,
};
use crate::plan::{FaultSpec, FaultTarget, PlanError, RunLimits, ScenarioPlan, TraceLimits};
use crate::rng::SimSeed;
use crate::scenarios::create_simulation;
use crate::storage::{
    FaultPlanError, FinalizationError, FinalizationViolation, PathError, StorageError,
    StorageInvariantViolation, StorageLimitsError,
};
use crate::trace::{
    BuildRevision, PROTOCOL_SCHEMA_VERSION, TRACE_SCHEMA_VERSION, TraceBuffer, TraceError,
    TraceEventKind, TraceFooter, TraceMetadata, TraceStatus,
};

pub const MAX_RUN_OUTPUT_BYTES: usize = 1_048_576;
pub const MESSAGE_LATENCY_NS: u64 = 25;
pub const MAX_SIM_PAYLOAD_BYTES: u64 = 65_536;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SimulationPayload {
    Wake { reason: WakeReason },
    Message(SimMessage),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SimMessage {
    message_id: MessageId,
    from: ActorId,
    to: ActorId,
    sequence: u64,
    generation: u64,
    payload_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimulationEvent {
    Wake {
        wake_id: WakeId,
        actor: ActorId,
        deadline: SimTime,
        reason: WakeReason,
    },
    Message {
        message_id: MessageId,
        from: ActorId,
        to: ActorId,
        sequence: u64,
        generation: u64,
        payload_bytes: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SimulationCause {
    CameraReopen(FailureCategory),
    Configuration(ConfigurationError),
    CameraConfigurationSubmission(CameraConfigurationSubmissionError),
    CameraDiscovery(CameraDiscoveryError),
    CameraAmbiguity(CameraAmbiguityResolutionError),
    Preview(PreviewFailure),
    Queue(QueueError),
    Protocol(ProtocolError),
    RecordingConfiguration(RecordingConfigurationError),
    RecordingStart(RecordingStartFailure),
    Recording(RecordingError),
    RecordingStorage(RecordingStorageError),
    HotPixelGeometry(HotPixelGeometryError),
    SensorGeometry(SensorGeometryError),
    LedgerViolation(LedgerViolation),
    Path(PathError),
    FaultPlan(FaultPlanError),
    StorageLimits(StorageLimitsError),
    Storage(StorageError),
    StorageInvariant(StorageInvariantViolation),
    Finalization(FinalizationError),
    FinalizationViolation(FinalizationViolation),
    Acquisition(AcquisitionFailure),
}

impl fmt::Display for SimulationCause {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CameraReopen(category) => write!(formatter, "camera reopen failed: {category}"),
            Self::Configuration(error) => write!(formatter, "camera configuration failed: {error}"),
            Self::CameraConfigurationSubmission(error) => {
                write!(formatter, "camera configuration submission failed: {error}")
            }
            Self::CameraDiscovery(error) => write!(formatter, "camera discovery failed: {error}"),
            Self::CameraAmbiguity(error) => {
                write!(formatter, "camera ambiguity resolution failed: {error}")
            }
            Self::Preview(error) => write!(formatter, "preview failed: {error}"),
            Self::Queue(error) => write!(formatter, "recording queue failed: {error}"),
            Self::Protocol(error) => write!(formatter, "capture protocol failed: {error}"),
            Self::RecordingConfiguration(error) => {
                write!(formatter, "recording configuration failed: {error}")
            }
            Self::RecordingStart(error) => {
                write!(formatter, "recording start failed: {error}")
            }
            Self::Recording(error) => write!(formatter, "recording policy failed: {error}"),
            Self::RecordingStorage(error) => {
                write!(formatter, "recording storage failed: {error}")
            }
            Self::HotPixelGeometry(error) => {
                write!(formatter, "hot-pixel geometry failed: {error}")
            }
            Self::SensorGeometry(error) => write!(formatter, "sensor geometry failed: {error}"),
            Self::LedgerViolation(violation) => {
                write!(
                    formatter,
                    "recording ledger verification failed: {violation:?}"
                )
            }
            Self::Path(error) => write!(formatter, "virtual path failed: {error}"),
            Self::FaultPlan(error) => write!(formatter, "fault plan failed: {error}"),
            Self::StorageLimits(error) => write!(formatter, "storage limits failed: {error}"),
            Self::Storage(error) => write!(formatter, "storage operation failed: {error}"),
            Self::StorageInvariant(error) => {
                write!(formatter, "storage invariant failed: {error}")
            }
            Self::Finalization(error) => write!(formatter, "finalization failed: {error}"),
            Self::FinalizationViolation(error) => {
                write!(formatter, "finalization invariant failed: {error}")
            }
            Self::Acquisition(error) => write!(formatter, "acquisition failed: {error}"),
        }
    }
}

impl std::error::Error for SimulationCause {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Configuration(error) => Some(error),
            Self::CameraConfigurationSubmission(error) => Some(error),
            Self::CameraDiscovery(error) => Some(error),
            Self::CameraAmbiguity(error) => Some(error),
            Self::Preview(error) => Some(error),
            Self::Queue(error) => Some(error),
            Self::Protocol(error) => Some(error),
            Self::RecordingConfiguration(error) => Some(error),
            Self::Recording(error) => Some(error),
            Self::RecordingStorage(error) => Some(error),
            Self::HotPixelGeometry(error) => Some(error),
            Self::SensorGeometry(error) => Some(error),
            Self::Path(error) => Some(error),
            Self::FaultPlan(error) => Some(error),
            Self::StorageLimits(error) => Some(error),
            Self::Storage(error) => Some(error),
            Self::StorageInvariant(error) => Some(error),
            Self::Finalization(error) => Some(error),
            Self::FinalizationViolation(error) => Some(error),
            Self::Acquisition(error) => Some(error),
            Self::CameraReopen(_)
            | Self::RecordingStart(_)
            | Self::LedgerViolation(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SimulationError {
    Kernel(KernelError),
    Oracle(OracleFailure),
    Trace(TraceError),
    TimeLimit {
        deadline: SimTime,
        limit: SimTime,
    },
    InvalidActor {
        actor: ActorId,
    },
    PayloadTooLarge {
        requested_bytes: u64,
        limit: u64,
    },
    MessageIdExhausted,
    UnexpectedWake {
        actor: ActorId,
        reason: WakeReason,
    },
    UnexpectedMessage {
        actor: ActorId,
        message_id: MessageId,
    },
    OutputTooLarge {
        bytes: usize,
        limit: usize,
    },
    InvalidFault {
        index: u32,
    },
    ServiceInvariant {
        code: u32,
    },
    Invariant {
        code: u32,
    },
    InvariantSource {
        code: u32,
        source: SimulationCause,
    },
    StorageFailure {
        failure: crate::StorageError,
    },
    FinalizationFailure {
        failure: crate::FinalizationError,
    },
    FinalizationViolation {
        violation: crate::FinalizationViolation,
    },
    StorageInvariant {
        violation: crate::StorageInvariantViolation,
    },
    StorageLimits {
        failure: crate::StorageLimitsError,
    },
    SupervisorOracle {
        error: crate::supervisor::SupervisorOracleError,
    },
}

impl fmt::Display for SimulationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Kernel(error) => write!(formatter, "kernel error: {error}"),
            Self::Oracle(error) => write!(formatter, "oracle error: {error}"),
            Self::Trace(error) => write!(formatter, "trace error: {error}"),
            Self::TimeLimit { deadline, limit } => write!(
                formatter,
                "deadline {} ns exceeds virtual time limit {} ns",
                deadline.nanoseconds(),
                limit.nanoseconds()
            ),
            Self::InvalidActor { actor } => {
                write!(formatter, "actor {} is invalid", actor.raw())
            }
            Self::PayloadTooLarge {
                requested_bytes,
                limit,
            } => write!(
                formatter,
                "message payload of {requested_bytes} bytes exceeds limit {limit}"
            ),
            Self::MessageIdExhausted => write!(formatter, "message identifier space exhausted"),
            Self::UnexpectedWake { actor, reason } => write!(
                formatter,
                "actor {} received unexpected wake {}",
                actor.raw(),
                reason.name()
            ),
            Self::UnexpectedMessage { actor, message_id } => write!(
                formatter,
                "actor {} received unexpected message {}",
                actor.raw(),
                message_id.raw()
            ),
            Self::OutputTooLarge { bytes, limit } => {
                write!(
                    formatter,
                    "canonical output of {bytes} bytes exceeds limit {limit}"
                )
            }
            Self::InvalidFault { index } => {
                write!(formatter, "fault {index} does not match the injected event")
            }
            Self::ServiceInvariant { code } => {
                write!(formatter, "service invariant {code} was violated")
            }
            Self::Invariant { code } => {
                write!(formatter, "simulation invariant {code} was violated")
            }
            Self::InvariantSource { code, source } => {
                write!(
                    formatter,
                    "simulation invariant {code} was violated: {source}"
                )
            }
            Self::StorageFailure { failure } => {
                write!(formatter, "storage failure: {failure}")
            }
            Self::FinalizationFailure { failure } => {
                write!(formatter, "finalization failure: {failure}")
            }
            Self::FinalizationViolation { violation } => {
                write!(formatter, "finalization invariant violation: {violation}")
            }
            Self::StorageInvariant { violation } => {
                write!(formatter, "storage invariant violation: {violation}")
            }
            Self::StorageLimits { failure } => {
                write!(formatter, "storage limits error: {failure}")
            }
            Self::SupervisorOracle { error } => {
                write!(formatter, "supervisor oracle error: {error}")
            }
        }
    }
}

impl std::error::Error for SimulationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Kernel(error) => Some(error),
            Self::Oracle(error) => Some(error),
            Self::Trace(error) => Some(error),
            Self::InvariantSource { source, .. } => Some(source),
            Self::StorageFailure { failure } => Some(failure),
            Self::FinalizationFailure { failure } => Some(failure),
            Self::FinalizationViolation { violation } => Some(violation),
            Self::StorageInvariant { violation } => Some(violation),
            Self::StorageLimits { failure } => Some(failure),
            Self::SupervisorOracle { error } => Some(error),
            Self::TimeLimit { .. }
            | Self::InvalidActor { .. }
            | Self::PayloadTooLarge { .. }
            | Self::MessageIdExhausted
            | Self::UnexpectedWake { .. }
            | Self::UnexpectedMessage { .. }
            | Self::OutputTooLarge { .. }
            | Self::InvalidFault { .. }
            | Self::ServiceInvariant { .. }
            | Self::Invariant { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoundFailure {
    Steps { steps: u64, limit: u64 },
    VirtualTime { deadline_ns: u64, limit_ns: u64 },
    PendingWakes { limit: usize },
}

impl fmt::Display for BoundFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Steps { steps, limit } => {
                write!(
                    formatter,
                    "step bound reached at {steps} with limit {limit}"
                )
            }
            Self::VirtualTime {
                deadline_ns,
                limit_ns,
            } => write!(
                formatter,
                "virtual time deadline {deadline_ns} ns exceeds limit {limit_ns} ns"
            ),
            Self::PendingWakes { limit } => {
                write!(formatter, "pending wake bound of {limit} reached")
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunFailure {
    Oracle(OracleFailure),
    Bound(BoundFailure),
    Simulation(SimulationError),
    Stalled { pending_wakes: u64 },
}

impl RunFailure {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Oracle(_) => "oracle",
            Self::Bound(_) => "bound",
            Self::Simulation(_) => "simulation",
            Self::Stalled { .. } => "stalled",
        }
    }
}

impl fmt::Display for RunFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Oracle(failure) => write!(formatter, "{failure}"),
            Self::Bound(failure) => write!(formatter, "{failure}"),
            Self::Simulation(error) => write!(formatter, "{error}"),
            Self::Stalled { pending_wakes } => {
                write!(
                    formatter,
                    "scenario stalled with {pending_wakes} pending wakes"
                )
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunOutcome {
    Passed,
    Failed(RunFailure),
}

#[derive(Debug)]
pub enum RunError {
    Plan(PlanError),
    Trace(TraceError),
    Kernel(KernelError),
}

impl fmt::Display for RunError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Plan(error) => write!(formatter, "{error}"),
            Self::Trace(error) => write!(formatter, "{error}"),
            Self::Kernel(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for RunError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Plan(error) => Some(error),
            Self::Trace(error) => Some(error),
            Self::Kernel(error) => Some(error),
        }
    }
}

pub struct RunnerOptions {
    pub build_revision: BuildRevision,
    pub registry: OracleRegistry,
}

impl Default for RunnerOptions {
    fn default() -> Self {
        Self {
            build_revision: BuildRevision::current(),
            registry: OracleRegistry::standard(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct RunReport {
    pub metadata: TraceMetadata,
    pub outcome: RunOutcome,
    pub steps: u64,
    pub final_time: SimTime,
    pub simulation_status: SimulationStatus,
    pub kernel: KernelCounters,
    pub trace: crate::trace::TraceArtifact,
    pub output: Vec<u8>,
    pub output_hash: OutputHash,
    pub oracle_execution: OracleExecution,
    pub replay_command: String,
}

pub(crate) fn push_output_line(output: &mut String, args: fmt::Arguments<'_>) {
    output.push_str(&args.to_string());
    output.push('\n');
}

impl RunReport {
    pub fn passed(&self) -> bool {
        matches!(self.outcome, RunOutcome::Passed)
    }

    pub fn render_report(&self) -> String {
        let mut output = String::new();
        let status = if self.passed() { "passed" } else { "failed" };
        push_output_line(&mut output, format_args!("status={status}"));
        push_output_line(
            &mut output,
            format_args!("seed={}", self.metadata.seed.value()),
        );
        push_output_line(
            &mut output,
            format_args!("scenario={}", self.metadata.scenario.name()),
        );
        push_output_line(
            &mut output,
            format_args!("config_sha256={}", self.metadata.config_hash.to_hex()),
        );
        push_output_line(
            &mut output,
            format_args!("build={}", self.metadata.build_revision.as_str()),
        );
        push_output_line(
            &mut output,
            format_args!("trace_schema={}", self.metadata.trace_schema_version),
        );
        push_output_line(
            &mut output,
            format_args!("protocol_schema={}", self.metadata.protocol_schema_version),
        );
        push_output_line(
            &mut output,
            format_args!("trace_sha256={}", self.trace.hash.to_hex()),
        );
        push_output_line(
            &mut output,
            format_args!("output_sha256={}", self.output_hash.to_hex()),
        );
        push_output_line(&mut output, format_args!("steps={}", self.steps));
        push_output_line(
            &mut output,
            format_args!("virtual_time_ns={}", self.final_time.nanoseconds()),
        );
        push_output_line(
            &mut output,
            format_args!("trace_records_total={}", self.trace.stats.total_records),
        );
        push_output_line(
            &mut output,
            format_args!("trace_records_stored={}", self.trace.stats.stored_records),
        );
        push_output_line(
            &mut output,
            format_args!("trace_records_dropped={}", self.trace.stats.dropped_records),
        );
        push_output_line(
            &mut output,
            format_args!("trace_bytes_stored={}", self.trace.stats.stored_bytes),
        );
        push_output_line(
            &mut output,
            format_args!("trace_bytes_dropped={}", self.trace.stats.dropped_bytes),
        );
        if let RunOutcome::Failed(failure) = &self.outcome {
            push_output_line(&mut output, format_args!("failure={}", failure.code()));
            push_output_line(&mut output, format_args!("detail={failure}"));
        }
        push_output_line(
            &mut output,
            format_args!("replay_command={}", self.replay_command),
        );
        output
    }
}

struct Runtime {
    metadata: TraceMetadata,
    limits: RunLimits,
    trace_limits: TraceLimits,
    kernel: SimKernel<SimulationPayload>,
    faults: Vec<FaultSpec>,
    trace: TraceBuffer,
    oracles: OracleRegistry,
    now: SimTime,
    steps: u64,
    status: SimulationStatus,
    next_message_id: u64,
    wake_occurrences: BTreeMap<ActorId, u64>,
    message_occurrences: u64,
}

impl Runtime {
    fn max_time(&self) -> SimTime {
        SimTime::from_nanoseconds(self.limits.max_virtual_time_ns)
    }

    fn find_fault(&self, target: FaultTarget) -> Option<(u32, FaultSpec)> {
        self.faults
            .iter()
            .copied()
            .enumerate()
            .find_map(|(index, fault)| {
                if fault.target() == target {
                    Some((index as u32, fault))
                } else {
                    None
                }
            })
    }

    fn next_wake_occurrence(&mut self, actor: ActorId) -> u64 {
        let occurrence = self.wake_occurrences.entry(actor).or_insert(0);
        let next = occurrence.saturating_add(1);
        *occurrence = next;
        next
    }

    fn next_message_occurrence(&mut self) -> u64 {
        self.message_occurrences = self.message_occurrences.saturating_add(1);
        self.message_occurrences
    }

    fn allocate_message_id(&mut self) -> Result<MessageId, SimulationError> {
        let raw = self.next_message_id;
        self.next_message_id = raw
            .checked_add(1)
            .ok_or(SimulationError::MessageIdExhausted)?;
        Ok(MessageId::new(raw))
    }

    fn record(&mut self, event: TraceEventKind) -> Result<(), SimulationError> {
        let record = self.trace.append(self.now, event);
        let kernel = self.kernel.counters();
        let trace = self.trace.stats();
        let context = OracleContext {
            metadata: &self.metadata,
            limits: &self.limits,
            trace_limits: &self.trace_limits,
            now: self.now,
            steps: self.steps,
            status: SimulationStatus::Running,
            kernel,
            trace,
        };
        self.oracles
            .observe(&record, &context)
            .map_err(SimulationError::Oracle)
    }

    fn record_without_observe(&mut self, event: TraceEventKind) {
        let _ = self.trace.append(self.now, event);
    }

    fn record_oracle_failed(&mut self, failure: OracleFailure) {
        self.record_without_observe(TraceEventKind::OracleFailed {
            oracle: failure.oracle,
            violation: failure.violation,
        });
    }
}

pub struct ScenarioContext<'a> {
    runtime: &'a mut Runtime,
}

impl<'a> ScenarioContext<'a> {
    pub fn now(&self) -> SimTime {
        self.runtime.now
    }

    pub fn step(&self) -> u64 {
        self.runtime.steps
    }

    pub fn wake_at_after(&self, delay: SimDuration) -> Result<WakeAt, SimulationError> {
        let deadline = self
            .runtime
            .now
            .checked_add(delay)
            .ok_or(SimulationError::TimeLimit {
                deadline: SimTime::MAX,
                limit: self.runtime.max_time(),
            })?;
        if deadline.nanoseconds() > self.runtime.limits.max_virtual_time_ns {
            return Err(SimulationError::TimeLimit {
                deadline,
                limit: self.runtime.max_time(),
            });
        }
        Ok(WakeAt::new(deadline))
    }

    pub fn schedule_wake(
        &mut self,
        actor: ActorId,
        wake_at: WakeAt,
        reason: WakeReason,
    ) -> Result<WakeId, SimulationError> {
        if actor.raw() == 0 {
            return Err(SimulationError::InvalidActor { actor });
        }
        let occurrence = self.runtime.next_wake_occurrence(actor);
        let fault = if occurrence <= u32::MAX as u64 {
            self.runtime.find_fault(FaultTarget::Wake {
                actor,
                ordinal: occurrence as u32,
            })
        } else {
            None
        };
        let mut deadline = wake_at.deadline();
        let mut stalled = false;
        if let Some((index, spec)) = fault {
            match spec {
                FaultSpec::DelayWake { delay_ns, .. } => {
                    let delay = SimDuration::from_nanoseconds(delay_ns);
                    deadline = deadline
                        .checked_add(delay)
                        .ok_or(SimulationError::TimeLimit {
                            deadline: SimTime::MAX,
                            limit: self.runtime.max_time(),
                        })?;
                }
                FaultSpec::StallWake { .. } => {
                    stalled = true;
                }
                FaultSpec::DropMessage { .. }
                | FaultSpec::DuplicateMessage { .. }
                | FaultSpec::CorruptSequence { .. }
                | FaultSpec::Replay { .. }
                | FaultSpec::Acquisition { .. }
                | FaultSpec::Supervisor { .. }
                | FaultSpec::Storage { .. } => {
                    return Err(SimulationError::InvalidFault { index });
                }
            }
        }
        if deadline.nanoseconds() > self.runtime.limits.max_virtual_time_ns {
            return Err(SimulationError::TimeLimit {
                deadline,
                limit: self.runtime.max_time(),
            });
        }
        let wake_id = self
            .runtime
            .kernel
            .schedule(
                actor,
                WakeAt::new(deadline),
                SimulationPayload::Wake { reason },
            )
            .map_err(SimulationError::Kernel)?;
        if let Some((index, spec)) = fault {
            self.runtime
                .record(TraceEventKind::FaultInjected { index, fault: spec })?;
        }
        self.runtime.record(TraceEventKind::WakeScheduled {
            wake_id,
            actor,
            deadline,
            reason,
        })?;
        if stalled && let Some(canceled) = self.runtime.kernel.cancel(wake_id) {
            self.runtime.record(TraceEventKind::WakeCanceled {
                wake_id,
                actor: canceled.actor(),
                deadline: canceled.deadline(),
                reason,
            })?;
        }
        Ok(wake_id)
    }

    pub fn cancel_wake(&mut self, wake_id: WakeId) -> Result<bool, SimulationError> {
        let Some(canceled) = self.runtime.kernel.cancel(wake_id) else {
            return Ok(false);
        };
        let actor = canceled.actor();
        let deadline = canceled.deadline();
        let payload = *canceled.payload();
        match payload {
            SimulationPayload::Wake { reason } => {
                self.runtime.record(TraceEventKind::WakeCanceled {
                    wake_id,
                    actor,
                    deadline,
                    reason,
                })?;
            }
            SimulationPayload::Message(message) => {
                self.runtime.record(TraceEventKind::MessageDropped {
                    message_id: message.message_id,
                    from: message.from,
                    to: message.to,
                    sequence: message.sequence,
                    payload_bytes: message.payload_bytes,
                })?;
            }
        }
        Ok(true)
    }

    pub fn send_message(
        &mut self,
        from: ActorId,
        to: ActorId,
        sequence: u64,
        generation: u64,
        payload_bytes: u64,
    ) -> Result<MessageId, SimulationError> {
        if from.raw() == 0 {
            return Err(SimulationError::InvalidActor { actor: from });
        }
        if to.raw() == 0 {
            return Err(SimulationError::InvalidActor { actor: to });
        }
        if payload_bytes > MAX_SIM_PAYLOAD_BYTES {
            return Err(SimulationError::PayloadTooLarge {
                requested_bytes: payload_bytes,
                limit: MAX_SIM_PAYLOAD_BYTES,
            });
        }
        let occurrence = self.runtime.next_message_occurrence();
        let fault = if occurrence <= u32::MAX as u64 {
            self.runtime.find_fault(FaultTarget::Message {
                ordinal: occurrence as u32,
            })
        } else {
            None
        };
        let delivery_deadline = self
            .runtime
            .now
            .checked_add(SimDuration::from_nanoseconds(MESSAGE_LATENCY_NS))
            .ok_or(SimulationError::TimeLimit {
                deadline: SimTime::MAX,
                limit: self.runtime.max_time(),
            })?;
        if delivery_deadline.nanoseconds() > self.runtime.limits.max_virtual_time_ns {
            return Err(SimulationError::TimeLimit {
                deadline: delivery_deadline,
                limit: self.runtime.max_time(),
            });
        }
        let base_id = self.runtime.allocate_message_id()?;
        let base = SimMessage {
            message_id: base_id,
            from,
            to,
            sequence,
            generation,
            payload_bytes,
        };
        let wake_at = WakeAt::new(delivery_deadline);
        match fault {
            None => {
                self.runtime
                    .kernel
                    .schedule(to, wake_at, SimulationPayload::Message(base))
                    .map_err(SimulationError::Kernel)?;
                self.runtime.record(TraceEventKind::MessageSent {
                    message_id: base_id,
                    from,
                    to,
                    sequence,
                    generation,
                    payload_bytes,
                })?;
            }
            Some((index, spec)) => match spec {
                FaultSpec::DropMessage { .. } => {
                    self.runtime.record(TraceEventKind::MessageSent {
                        message_id: base_id,
                        from,
                        to,
                        sequence,
                        generation,
                        payload_bytes,
                    })?;
                    self.runtime
                        .record(TraceEventKind::FaultInjected { index, fault: spec })?;
                    self.runtime.record(TraceEventKind::MessageDropped {
                        message_id: base_id,
                        from,
                        to,
                        sequence,
                        payload_bytes,
                    })?;
                }
                FaultSpec::DuplicateMessage { .. } => {
                    let duplicate_id = self.runtime.allocate_message_id()?;
                    let duplicate = SimMessage {
                        message_id: duplicate_id,
                        ..base
                    };
                    self.runtime
                        .kernel
                        .schedule(to, wake_at, SimulationPayload::Message(base))
                        .map_err(SimulationError::Kernel)?;
                    self.runtime
                        .kernel
                        .schedule(to, wake_at, SimulationPayload::Message(duplicate))
                        .map_err(SimulationError::Kernel)?;
                    self.runtime.record(TraceEventKind::MessageSent {
                        message_id: base_id,
                        from,
                        to,
                        sequence,
                        generation,
                        payload_bytes,
                    })?;
                    self.runtime
                        .record(TraceEventKind::FaultInjected { index, fault: spec })?;
                    self.runtime.record(TraceEventKind::MessageDuplicated {
                        original_id: base_id,
                        duplicate_id,
                        from,
                        to,
                        sequence,
                        payload_bytes,
                    })?;
                }
                FaultSpec::CorruptSequence { delta, .. } => {
                    let corrupted_sequence = sequence.wrapping_add(delta as u64);
                    let corrupted = SimMessage {
                        sequence: corrupted_sequence,
                        ..base
                    };
                    self.runtime
                        .kernel
                        .schedule(to, wake_at, SimulationPayload::Message(corrupted))
                        .map_err(SimulationError::Kernel)?;
                    self.runtime.record(TraceEventKind::MessageSent {
                        message_id: base_id,
                        from,
                        to,
                        sequence,
                        generation,
                        payload_bytes,
                    })?;
                    self.runtime
                        .record(TraceEventKind::FaultInjected { index, fault: spec })?;
                    self.runtime.record(TraceEventKind::MessageCorrupted {
                        message_id: base_id,
                        original_sequence: sequence,
                        corrupted_sequence,
                    })?;
                }
                FaultSpec::DelayWake { .. }
                | FaultSpec::StallWake { .. }
                | FaultSpec::Replay { .. }
                | FaultSpec::Acquisition { .. }
                | FaultSpec::Supervisor { .. }
                | FaultSpec::Storage { .. } => {
                    return Err(SimulationError::InvalidFault { index });
                }
            },
        }
        Ok(base_id)
    }

    pub fn record_event(&mut self, event: TraceEventKind) -> Result<(), SimulationError> {
        self.runtime.record(event)
    }

    pub fn take_fault(
        &mut self,
        target: FaultTarget,
    ) -> Result<Option<FaultSpec>, SimulationError> {
        let Some((index, spec)) = self.runtime.find_fault(target) else {
            return Ok(None);
        };
        self.runtime
            .record(TraceEventKind::FaultInjected { index, fault: spec })?;
        Ok(Some(spec))
    }

    pub fn replay_fault(&mut self, ordinal: u32) -> Result<Option<FaultSpec>, SimulationError> {
        self.take_fault(FaultTarget::Replay { ordinal })
    }

    pub fn storage_fault(&mut self, ordinal: u32) -> Result<Option<FaultSpec>, SimulationError> {
        self.take_fault(FaultTarget::Storage { ordinal })
    }
}

fn classify_simulation_error(error: SimulationError) -> RunFailure {
    match error {
        SimulationError::Oracle(failure) => RunFailure::Oracle(failure),
        SimulationError::TimeLimit { deadline, limit } => {
            RunFailure::Bound(BoundFailure::VirtualTime {
                deadline_ns: deadline.nanoseconds(),
                limit_ns: limit.nanoseconds(),
            })
        }
        SimulationError::Kernel(KernelError::PendingWakeLimit { limit }) => {
            RunFailure::Bound(BoundFailure::PendingWakes { limit })
        }
        other => RunFailure::Simulation(other),
    }
}

fn classify_kernel_error(error: KernelError) -> RunFailure {
    match error {
        KernelError::PendingWakeLimit { limit } => {
            RunFailure::Bound(BoundFailure::PendingWakes { limit })
        }
        other => RunFailure::Simulation(SimulationError::Kernel(other)),
    }
}

fn build_replay_command(
    seed: SimSeed,
    plan_json: &str,
    trace_hash: crate::digest::TraceHash,
    output_hash: OutputHash,
) -> String {
    format!(
        "capture-sim replay --seed {} --plan-json '{}' --expected-trace-hash {} --expected-output-hash {}",
        seed.value(),
        plan_json,
        trace_hash.to_hex(),
        output_hash.to_hex()
    )
}

pub fn run_scenario(seed: SimSeed, plan: &ScenarioPlan) -> Result<RunReport, RunError> {
    run_scenario_with_options(seed, plan, RunnerOptions::default())
}

pub fn run_scenario_with_options(
    seed: SimSeed,
    plan: &ScenarioPlan,
    options: RunnerOptions,
) -> Result<RunReport, RunError> {
    plan.validate().map_err(RunError::Plan)?;
    let plan_json = plan.canonical_json().map_err(RunError::Plan)?;
    let config_hash = ConfigHash::from_bytes(sha256(plan_json.as_bytes()));
    let metadata = TraceMetadata {
        trace_schema_version: TRACE_SCHEMA_VERSION,
        protocol_schema_version: PROTOCOL_SCHEMA_VERSION,
        scenario: plan.scenario,
        seed,
        config_hash,
        build_revision: options.build_revision,
    };
    let trace_buffer = TraceBuffer::new(metadata.clone(), plan.trace).map_err(RunError::Trace)?;
    let clock = SimClock::new(SimTime::ZERO);
    let kernel =
        SimKernel::new(clock, plan.limits.max_pending_wakes as usize).map_err(RunError::Kernel)?;
    let mut runtime = Runtime {
        metadata,
        limits: plan.limits,
        trace_limits: plan.trace,
        kernel,
        faults: plan.faults.clone(),
        trace: trace_buffer,
        oracles: options.registry,
        now: SimTime::ZERO,
        steps: 0,
        status: SimulationStatus::Running,
        next_message_id: 1,
        wake_occurrences: BTreeMap::new(),
        message_occurrences: 0,
    };
    let mut simulation = create_simulation(plan.scenario, seed);
    let mut failure: Option<RunFailure> = None;

    {
        let mut context = ScenarioContext {
            runtime: &mut runtime,
        };
        if let Err(error) = simulation.start(&mut context) {
            failure = Some(classify_simulation_error(error));
        }
    }

    while failure.is_none() {
        if simulation.is_complete() {
            runtime.status = SimulationStatus::Completed;
            break;
        }
        if runtime.steps >= plan.limits.max_steps {
            failure = Some(RunFailure::Bound(BoundFailure::Steps {
                steps: runtime.steps,
                limit: plan.limits.max_steps,
            }));
            break;
        }
        let wake = match runtime.kernel.pop_next() {
            Ok(Some(wake)) => wake,
            Ok(None) => {
                runtime.status = SimulationStatus::Stalled;
                break;
            }
            Err(error) => {
                failure = Some(classify_kernel_error(error));
                break;
            }
        };
        runtime.steps = runtime.steps.saturating_add(1);
        runtime.now = wake.deadline();
        let actor = wake.actor();
        let deadline = wake.deadline();
        let wake_id = wake.id();
        let payload = *wake.payload();
        let event_result = match payload {
            SimulationPayload::Wake { reason } => runtime
                .record(TraceEventKind::WakeFired {
                    wake_id,
                    actor,
                    deadline,
                    reason,
                })
                .map_err(classify_simulation_error)
                .map(|_| SimulationEvent::Wake {
                    wake_id,
                    actor,
                    deadline,
                    reason,
                }),
            SimulationPayload::Message(message) => runtime
                .record(TraceEventKind::MessageDelivered {
                    message_id: message.message_id,
                    from: message.from,
                    to: message.to,
                    sequence: message.sequence,
                    generation: message.generation,
                    payload_bytes: message.payload_bytes,
                })
                .map_err(classify_simulation_error)
                .map(|_| SimulationEvent::Message {
                    message_id: message.message_id,
                    from: message.from,
                    to: message.to,
                    sequence: message.sequence,
                    generation: message.generation,
                    payload_bytes: message.payload_bytes,
                }),
        };
        let event = match event_result {
            Ok(event) => event,
            Err(run_failure) => {
                failure = Some(run_failure);
                break;
            }
        };
        let handled = {
            let mut context = ScenarioContext {
                runtime: &mut runtime,
            };
            simulation.handle(event, &mut context)
        };
        if let Err(error) = handled {
            failure = Some(classify_simulation_error(error));
            break;
        }
    }

    if failure.is_none()
        && matches!(
            runtime.status,
            SimulationStatus::Completed | SimulationStatus::Stalled
        )
    {
        let kernel = runtime.kernel.counters();
        let trace = runtime.trace.stats();
        let finish_status = runtime.status;
        let context = OracleContext {
            metadata: &runtime.metadata,
            limits: &runtime.limits,
            trace_limits: &runtime.trace_limits,
            now: runtime.now,
            steps: runtime.steps,
            status: finish_status,
            kernel,
            trace,
        };
        if let Err(oracle_failure) = runtime.oracles.finish(&context) {
            failure = Some(RunFailure::Oracle(oracle_failure));
        }
    }

    if failure.is_none() && runtime.status == SimulationStatus::Stalled {
        failure = Some(RunFailure::Stalled {
            pending_wakes: runtime.kernel.counters().pending,
        });
    }

    let output = match simulation.canonical_output() {
        Ok(bytes) if bytes.len() <= MAX_RUN_OUTPUT_BYTES => bytes,
        Ok(bytes) => {
            if failure.is_none() {
                failure = Some(RunFailure::Simulation(SimulationError::OutputTooLarge {
                    bytes: bytes.len(),
                    limit: MAX_RUN_OUTPUT_BYTES,
                }));
            }
            Vec::new()
        }
        Err(error) => {
            if failure.is_none() {
                failure = Some(classify_simulation_error(error));
            }
            Vec::new()
        }
    };
    if let Some(run_failure) = &failure {
        if let RunFailure::Oracle(oracle_failure) = run_failure {
            runtime.record_oracle_failed(*oracle_failure);
        }
        runtime.status = SimulationStatus::Failed;
    }
    let output_hash = OutputHash::from_bytes(sha256(&output));
    let outcome = match failure {
        Some(run_failure) => RunOutcome::Failed(run_failure),
        None => RunOutcome::Passed,
    };
    let final_status = if matches!(outcome, RunOutcome::Passed) {
        TraceStatus::Passed
    } else {
        TraceStatus::Failed
    };
    let trace_metadata = runtime.metadata.clone();
    let steps = runtime.steps;
    let final_time = runtime.now;
    let simulation_status = runtime.status;
    let kernel = runtime.kernel.counters();
    let oracle_execution = runtime.oracles.execution().clone();
    let trace = runtime.trace.finalize(TraceFooter {
        steps,
        final_time,
        status: final_status,
    });
    let replay_command = build_replay_command(seed, &plan_json, trace.hash, output_hash);
    Ok(RunReport {
        metadata: trace_metadata,
        outcome,
        steps,
        final_time,
        simulation_status,
        kernel,
        trace,
        output,
        output_hash,
        oracle_execution,
        replay_command,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        BoundFailure, MAX_RUN_OUTPUT_BYTES, RunError, RunFailure, RunOutcome, RunnerOptions,
        SimulationCause, SimulationError, run_scenario, run_scenario_with_options,
    };
    use crate::clock::SimTime;
    use crate::kernel::ActorId;
    use crate::oracles::{
        Oracle, OracleContext, OracleFailure, OracleId, OracleRegistry, OracleViolation,
        ProtocolViolation, SimulationStatus,
    };
    use crate::plan::{FaultSpec, PlanError, PlanField, ScenarioId, ScenarioPlan, TraceLimits};
    use crate::rng::SimSeed;
    use crate::trace::{BuildRevision, TraceEventKind, TraceRecord};
    use native_acquisition::{
        RecordingStorageError, RecordingStorageFailure, RecordingStorageOperation,
        RecordingStorageSourceError,
    };
    use std::fmt;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct StorageLeaf {
        code: u32,
    }

    impl fmt::Display for StorageLeaf {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(formatter, "storage leaf {}", self.code)
        }
    }

    impl std::error::Error for StorageLeaf {}

    fn default_plan() -> ScenarioPlan {
        ScenarioPlan::default_for(ScenarioId::ProtocolPipeline)
    }

    #[test]
    fn simulation_error_preserves_typed_source_chain() -> Result<(), String> {
        let geometry_error = match native_stream_types::SensorGeometry::new(0, 0) {
            Ok(_) => return Err("zero sensor geometry must be rejected".to_owned()),
            Err(error) => error,
        };
        let error = SimulationError::InvariantSource {
            code: 4,
            source: SimulationCause::SensorGeometry(geometry_error),
        };
        let cause = std::error::Error::source(&error)
            .ok_or_else(|| "simulation source cause missing".to_owned())?;
        if !cause.is::<SimulationCause>() {
            return Err(format!("unexpected simulation source: {cause:?}"));
        }
        let source = std::error::Error::source(cause)
            .ok_or_else(|| "sensor geometry source missing".to_owned())?;
        if !source.is::<native_stream_types::SensorGeometryError>() {
            return Err(format!("unexpected geometry source: {source:?}"));
        }
        if !error.to_string().contains("simulation invariant 4") {
            return Err(format!("missing invariant context: {error}"));
        }
        Ok(())
    }

    #[test]
    fn simulation_cause_delegates_typed_recording_storage_source() -> Result<(), String> {
        let leaf = StorageLeaf { code: 17 };
        let storage_error = RecordingStorageError::new(
            RecordingStorageOperation::RemovePiezoSpool,
            RecordingStorageFailure::Finalization {
                source: RecordingStorageSourceError::new(leaf.clone()),
            },
        );
        let cause = SimulationCause::RecordingStorage(storage_error.clone());
        let cause_source = std::error::Error::source(&cause)
            .ok_or_else(|| "recording storage source missing".to_owned())?;
        let typed = cause_source
            .downcast_ref::<RecordingStorageError>()
            .ok_or_else(|| format!("unexpected cause source: {cause_source:?}"))?;
        if typed != &storage_error {
            return Err("recording storage source mismatch".to_owned());
        }
        let failure = std::error::Error::source(typed)
            .and_then(|source| source.downcast_ref::<RecordingStorageFailure>())
            .ok_or_else(|| "recording storage failure source missing".to_owned())?;
        if !matches!(failure, RecordingStorageFailure::Finalization { .. }) {
            return Err(format!("unexpected failure source: {failure:?}"));
        }
        let wrapper = std::error::Error::source(failure)
            .and_then(|source| source.downcast_ref::<RecordingStorageSourceError>())
            .ok_or_else(|| "recording storage leaf wrapper missing".to_owned())?;
        let leaf_source = std::error::Error::source(wrapper)
            .and_then(|source| source.downcast_ref::<StorageLeaf>())
            .ok_or_else(|| "recording storage leaf source missing".to_owned())?;
        if leaf_source != &leaf {
            return Err(format!("unexpected storage leaf source: {leaf_source:?}"));
        }
        Ok(())
    }

    #[test]
    fn protocol_pipeline_passes_and_is_deterministic() {
        let plan = default_plan();
        let first = run_scenario(SimSeed::new(42), &plan).unwrap();
        let second = run_scenario(SimSeed::new(42), &plan).unwrap();
        assert_eq!(first.outcome, RunOutcome::Passed);
        assert_eq!(second.outcome, RunOutcome::Passed);
        assert!(first.passed());
        assert_eq!(first.metadata.seed, SimSeed::new(42));
        assert_eq!(first.metadata.scenario, ScenarioId::ProtocolPipeline);
        assert_eq!(first.metadata.trace_schema_version, 1);
        assert_eq!(first.metadata.protocol_schema_version, 1);
        assert_eq!(first.metadata.build_revision, BuildRevision::current());
        assert_eq!(first.trace.bytes, second.trace.bytes);
        assert_eq!(first.trace.hash, second.trace.hash);
        assert_eq!(first.output, second.output);
        assert_eq!(first.output_hash, second.output_hash);
        assert_eq!(first.replay_command, second.replay_command);
        assert!(first.steps > 0);
        assert!(first.final_time > SimTime::ZERO);
        assert_eq!(first.trace.stats.dropped_records, 0);
        assert!(first.trace.stats.stored_records > 0);
        assert!(first.output.len() <= MAX_RUN_OUTPUT_BYTES);
        assert!(
            first
                .replay_command
                .starts_with("capture-sim replay --seed 42 --plan-json '")
        );
        assert!(first.replay_command.contains(&first.trace.hash.to_hex()));
        assert!(first.replay_command.contains(&first.output_hash.to_hex()));
        let report = first.render_report();
        assert!(report.contains("status=passed"));
        assert!(report.contains("config_sha256="));
        assert!(report.contains("replay_command=capture-sim replay --seed 42"));
        let simulation_status = first.simulation_status;
        assert_eq!(simulation_status, SimulationStatus::Completed);
        assert_eq!(first.kernel.pending, 0);
        assert_eq!(first.kernel.canceled, 4);
        assert_eq!(
            first.kernel.scheduled,
            first.kernel.fired + first.kernel.canceled
        );
    }

    #[test]
    fn different_seed_changes_schedule_and_output() {
        let plan = default_plan();
        let first = run_scenario(SimSeed::new(1), &plan).unwrap();
        let second = run_scenario(SimSeed::new(2), &plan).unwrap();
        assert_eq!(first.outcome, RunOutcome::Passed);
        assert_eq!(second.outcome, RunOutcome::Passed);
        assert_ne!(first.trace.bytes, second.trace.bytes);
        assert_ne!(first.trace.hash, second.trace.hash);
        assert_ne!(first.output, second.output);
        assert_ne!(first.output_hash, second.output_hash);
    }

    #[test]
    fn injected_faults_are_recovered_and_recorded() {
        let fault_cases = [
            FaultSpec::DelayWake {
                actor: ActorId::new(1),
                ordinal: 1,
                delay_ns: 77,
            },
            FaultSpec::DropMessage { ordinal: 1 },
            FaultSpec::DuplicateMessage { ordinal: 1 },
            FaultSpec::CorruptSequence {
                ordinal: 1,
                delta: 1000,
            },
        ];
        for fault in fault_cases {
            let mut plan = default_plan();
            plan.faults.push(fault);
            let first = run_scenario(SimSeed::new(9), &plan).unwrap();
            let second = run_scenario(SimSeed::new(9), &plan).unwrap();
            assert_eq!(
                first.outcome,
                RunOutcome::Passed,
                "fault {:?} failed: {:?}",
                fault,
                first.outcome
            );
            assert_eq!(first.trace.bytes, second.trace.bytes);
            assert_eq!(first.trace.hash, second.trace.hash);
            let trace_text = String::from_utf8(first.trace.bytes.clone()).unwrap();
            assert!(trace_text.contains("fault_injected"));
            assert!(trace_text.contains(fault.kind_name()));
            match fault {
                FaultSpec::DelayWake { .. } => {
                    assert!(trace_text.contains("kind=delay_wake"));
                }
                FaultSpec::DropMessage { .. } => {
                    assert!(trace_text.contains("message_dropped"));
                }
                FaultSpec::DuplicateMessage { .. } => {
                    assert!(trace_text.contains("message_duplicated"));
                }
                FaultSpec::CorruptSequence { .. } => {
                    assert!(trace_text.contains("message_corrupted"));
                }
                FaultSpec::StallWake { .. }
                | FaultSpec::Replay { .. }
                | FaultSpec::Acquisition { .. }
                | FaultSpec::Supervisor { .. }
                | FaultSpec::Storage { .. } => {}
            }
        }
    }

    #[test]
    fn stalled_wake_fails_liveness_with_replay_command() {
        let mut plan = default_plan();
        plan.faults.push(FaultSpec::StallWake {
            actor: ActorId::new(2),
            ordinal: 1,
        });
        let first = run_scenario(SimSeed::new(42), &plan).unwrap();
        let second = run_scenario(SimSeed::new(42), &plan).unwrap();
        assert_eq!(first.trace.bytes, second.trace.bytes);
        assert_eq!(first.trace.hash, second.trace.hash);
        match &first.outcome {
            RunOutcome::Failed(RunFailure::Oracle(failure)) => {
                assert_eq!(failure.oracle, OracleId::Liveness);
                assert_eq!(failure.violation.family(), "liveness");
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        let report = first.render_report();
        assert!(report.contains("status=failed"));
        assert!(report.contains("seed=42"));
        assert!(report.contains("failure=oracle"));
        assert!(report.contains(&format!("trace_sha256={}", first.trace.hash.to_hex())));
        assert!(report.contains("replay_command=capture-sim replay --seed 42 --plan-json '"));
        assert!(report.contains(&format!(
            "--expected-trace-hash {}",
            first.trace.hash.to_hex()
        )));
        let expected_command = format!(
            "capture-sim replay --seed 42 --plan-json '{}' --expected-trace-hash {} --expected-output-hash {}",
            plan.canonical_json().unwrap(),
            first.trace.hash.to_hex(),
            first.output_hash.to_hex()
        );
        assert_eq!(first.replay_command, expected_command);
    }

    #[test]
    fn step_and_time_bounds_fail_with_typed_failures() {
        let mut step_plan = default_plan();
        step_plan.limits.max_steps = 1;
        let step_report = run_scenario(SimSeed::new(5), &step_plan).unwrap();
        assert!(matches!(
            step_report.outcome,
            RunOutcome::Failed(RunFailure::Bound(BoundFailure::Steps {
                steps: 1,
                limit: 1
            }))
        ));
        assert!(
            step_report
                .render_report()
                .contains("replay_command=capture-sim replay --seed 5")
        );

        let mut time_plan = default_plan();
        time_plan.limits.max_virtual_time_ns = 10;
        let time_report = run_scenario(SimSeed::new(5), &time_plan).unwrap();
        assert!(matches!(
            time_report.outcome,
            RunOutcome::Failed(RunFailure::Bound(BoundFailure::VirtualTime {
                limit_ns: 10,
                ..
            }))
        ));
        assert!(time_report.render_report().contains("failure=bound"));

        let mut pending_plan = default_plan();
        pending_plan.limits.max_pending_wakes = 1;
        let pending_report = run_scenario(SimSeed::new(5), &pending_plan).unwrap();
        assert!(matches!(
            pending_report.outcome,
            RunOutcome::Failed(RunFailure::Bound(BoundFailure::PendingWakes { limit: 1 }))
        ));
    }

    #[test]
    fn trace_truncation_keeps_oracles_and_replay_deterministic() {
        let mut plan = default_plan();
        plan.trace = TraceLimits {
            max_records: 8,
            max_bytes: 4096,
        };
        let first = run_scenario(SimSeed::new(11), &plan).unwrap();
        let second = run_scenario(SimSeed::new(11), &plan).unwrap();
        assert_eq!(first.outcome, RunOutcome::Passed);
        assert!(first.trace.stats.total_records > first.trace.stats.stored_records);
        assert!(first.trace.stats.stored_records <= 8);
        assert!(first.trace.stats.dropped_records > 0);
        assert!(first.trace.stats.dropped_bytes > 0);
        assert!(first.trace.bytes.len() <= 4096);
        assert_eq!(first.trace.bytes, second.trace.bytes);
        assert_eq!(first.trace.hash, second.trace.hash);
        assert_eq!(first.output, second.output);
    }

    struct FailingOracle;

    impl Oracle for FailingOracle {
        fn id(&self) -> OracleId {
            OracleId::Protocol
        }

        fn observe(
            &mut self,
            record: &TraceRecord,
            context: &OracleContext<'_>,
        ) -> Result<(), OracleFailure> {
            if matches!(record.event, TraceEventKind::RequestIssued { .. }) {
                Err(OracleFailure::new(
                    OracleId::Protocol,
                    OracleViolation::Protocol(ProtocolViolation::DuplicateIssue {
                        actor: ActorId::new(1),
                        sequence: 1,
                    }),
                    context.now,
                    context.steps,
                ))
            } else {
                Ok(())
            }
        }

        fn finish(&mut self, _context: &OracleContext<'_>) -> Result<(), OracleFailure> {
            Ok(())
        }
    }

    #[test]
    fn oracle_failure_report_contains_exact_replay_command() {
        let plan = default_plan();
        let options = || RunnerOptions {
            build_revision: BuildRevision::current(),
            registry: {
                let mut registry = OracleRegistry::new();
                registry.register(Box::new(FailingOracle)).unwrap();
                registry
            },
        };
        let first = run_scenario_with_options(SimSeed::new(9), &plan, options()).unwrap();
        let second = run_scenario_with_options(SimSeed::new(9), &plan, options()).unwrap();
        assert!(matches!(
            &first.outcome,
            RunOutcome::Failed(RunFailure::Oracle(failure))
                if failure.oracle == OracleId::Protocol
        ));
        assert_eq!(first.trace.bytes, second.trace.bytes);
        assert_eq!(first.trace.hash, second.trace.hash);
        assert_eq!(first.output, second.output);
        let report = first.render_report();
        assert!(report.contains("failure=oracle"));
        assert!(report.contains("detail=protocol oracle failed"));
        assert!(report.contains("replay_command=capture-sim replay --seed 9 --plan-json '"));
        assert!(report.contains(&format!(
            "--expected-trace-hash {}",
            first.trace.hash.to_hex()
        )));
        assert!(report.contains(&format!(
            "--expected-output-hash {}",
            first.output_hash.to_hex()
        )));
        let trace_text = String::from_utf8(first.trace.bytes.clone()).unwrap();
        assert!(
            trace_text.contains("oracle_failed oracle=protocol violation=protocol.duplicate_issue")
        );
    }

    #[test]
    fn invalid_plans_are_rejected_before_execution() {
        let mut plan = default_plan();
        plan.limits.max_steps = 0;
        assert!(matches!(
            run_scenario(SimSeed::new(1), &plan),
            Err(RunError::Plan(PlanError::ZeroField {
                field: PlanField::MaxSteps
            }))
        ));
        let mut plan = default_plan();
        plan.trace = TraceLimits {
            max_records: 1,
            max_bytes: 64,
        };
        assert!(matches!(
            run_scenario(SimSeed::new(1), &plan),
            Err(RunError::Plan(PlanError::BelowMinimum { .. }))
        ));
    }
}
