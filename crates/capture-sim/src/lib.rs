mod acquisition;
mod clock;
mod digest;
mod kernel;
mod oracles;
mod plan;
mod replay;
mod rng;
mod runner;
mod scenarios;
mod service;
mod storage;
pub mod supervisor;
mod trace;

pub use clock::{ClockError, SimClock, SimDuration, SimTime, WakeAt};
pub use digest::{ConfigHash, HashError, OutputHash, TraceHash};
pub use kernel::{
    ActorId, KernelCounters, KernelError, MessageId, ScheduledWake, SimKernel, WakeId, WakeReason,
};
pub use oracles::{
    AccountingViolation, AcquisitionViolation, BoundsViolation, LivenessViolation, Oracle,
    OracleContext, OracleExecution, OracleFailure, OracleId, OracleRegistry, OracleRegistryError,
    OracleViolation, ProtocolViolation, ReplayViolation, SimulationStatus, StorageViolation,
};
pub use plan::{
    AcquisitionFault, FAULT_KIND_NAMES, FaultPlanError, FaultSpec, FaultTarget, MAX_FAULT_DELAY_NS,
    MAX_FAULT_SPECS, MAX_PENDING_WAKES, MAX_PLAN_CANONICAL_BYTES, MAX_PLAN_INPUT_BYTES, MAX_STEPS,
    MAX_TRACE_BYTES, MAX_TRACE_RECORDS, MAX_VIRTUAL_TIME_NS, MIN_TRACE_BYTES, PLAN_VERSION,
    PlanError, PlanField, ReplayFault, RunLimits, ScenarioId, ScenarioPlan, StorageFault,
    TraceLimits,
};
pub use rng::{DetRng, RngDomain, RngStream, SimSeed};
pub use runner::{
    BoundFailure, MAX_RUN_OUTPUT_BYTES, MAX_SIM_PAYLOAD_BYTES, MESSAGE_LATENCY_NS, RunError,
    RunFailure, RunOutcome, RunReport, RunnerOptions, ScenarioContext, SimulationError,
    SimulationEvent, run_scenario, run_scenario_with_options,
};
pub use scenarios::Simulation;
pub use storage::*;
pub use trace::{
    AcquisitionBatchOutcome, AcquisitionCameraAction, AcquisitionChannel, AcquisitionChannelHealth,
    AcquisitionConfigurationDecision, AcquisitionHotPixelStatus, AcquisitionPiezoOutcome,
    AcquisitionPreviewState, AcquisitionRecordingState, AcquisitionRerunState,
    AcquisitionStartFailure, AcquisitionTraceEvent, BUILD_REVISION, BuildRevision,
    PROTOCOL_SCHEMA_VERSION, ReplayCommandOutcome, ReplayDecodeFaultKind, ReplayExportTracePhase,
    ReplayFinalizationOutcome, ReplayLifecycleState, ReplayOperationTrace, ReplayOutputFailureKind,
    ReplayOutputTraceEvent, ReplayOutputTraceKind, ReplayTraceEvent, RequestRejection,
    ResponseRejection, ServiceTraceEvent, ServiceTraceInput, ServiceTraceOutcome,
    StorageTraceEvent, StorageTraceOutcome, StorageTracePhase, SupervisorTraceEvent,
    TRACE_SCHEMA_VERSION, TraceArtifact, TraceBuffer, TraceError, TraceEventKind, TraceFooter,
    TraceMetadata, TraceRecord, TraceStats, TraceStatus,
};
