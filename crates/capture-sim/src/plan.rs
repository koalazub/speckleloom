use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::digest::{ConfigHash, sha256};
use crate::kernel::ActorId;
use crate::supervisor::SupervisorFault;

pub const PLAN_VERSION: u32 = 1;
pub const MAX_PLAN_INPUT_BYTES: usize = 16 * 1024;
pub const MAX_PLAN_CANONICAL_BYTES: usize = 64 * 1024;
pub const MAX_STEPS: u64 = 1_000_000;
pub const MAX_VIRTUAL_TIME_NS: u64 = 86_400_000_000_000;
pub const MAX_PENDING_WAKES: u64 = 65_536;
pub const MAX_TRACE_RECORDS: u64 = 131_072;
pub const MAX_TRACE_BYTES: u64 = 16 * 1024 * 1024;
pub const MIN_TRACE_BYTES: u64 = 512;
pub const MAX_FAULT_SPECS: usize = 256;
pub const MAX_FAULT_DELAY_NS: u64 = 86_400_000_000_000;

pub const FAULT_KIND_NAMES: [&str; 9] = [
    "delay_wake",
    "stall_wake",
    "drop_message",
    "duplicate_message",
    "corrupt_sequence",
    "replay_fault",
    "acquisition_fault",
    "supervisor_fault",
    "storage_fault",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScenarioId {
    ProtocolPipeline,
    AppService,
    ReplayWorker,
    AcquisitionRecording,
    SupervisorProcess,
    StorageLifecycle,
}

impl ScenarioId {
    pub const ALL: &'static [ScenarioId] = &[
        Self::ProtocolPipeline,
        Self::AppService,
        Self::ReplayWorker,
        Self::AcquisitionRecording,
        Self::SupervisorProcess,
        Self::StorageLifecycle,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::ProtocolPipeline => "protocol_pipeline",
            Self::AppService => "app_service",
            Self::ReplayWorker => "replay_worker",
            Self::AcquisitionRecording => "acquisition_recording",
            Self::SupervisorProcess => "supervisor_process",
            Self::StorageLifecycle => "storage_lifecycle",
        }
    }

    pub fn parse(input: &str) -> Result<Self, PlanError> {
        match input {
            "protocol_pipeline" => Ok(Self::ProtocolPipeline),
            "app_service" => Ok(Self::AppService),
            "replay_worker" => Ok(Self::ReplayWorker),
            "acquisition_recording" => Ok(Self::AcquisitionRecording),
            "supervisor_process" => Ok(Self::SupervisorProcess),
            "storage_lifecycle" => Ok(Self::StorageLifecycle),
            _ => Err(PlanError::UnknownScenario {
                name: input.to_owned(),
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcquisitionFault {
    HotplugDisconnect,
    UsbBusy,
    EnumerationFailed,
    BadConfiguration,
    ConfigurationStaleTicket,
    ProtocolOverflow,
    DecodeError,
    QueueOverflow,
    StorageStartFailure,
    SlowPreviewConsumer,
    FailedPreviewConsumer,
    SlowRerunConsumer,
    FailedRerunConsumer,
    StorageDerivedFailure,
    StoragePiezoFailure,
    StorageRawFailure,
    StorageMcapFinishFailure,
}

impl AcquisitionFault {
    pub const ALL: [Self; 17] = [
        Self::HotplugDisconnect,
        Self::UsbBusy,
        Self::EnumerationFailed,
        Self::BadConfiguration,
        Self::ConfigurationStaleTicket,
        Self::ProtocolOverflow,
        Self::DecodeError,
        Self::QueueOverflow,
        Self::StorageStartFailure,
        Self::SlowPreviewConsumer,
        Self::FailedPreviewConsumer,
        Self::SlowRerunConsumer,
        Self::FailedRerunConsumer,
        Self::StorageDerivedFailure,
        Self::StoragePiezoFailure,
        Self::StorageRawFailure,
        Self::StorageMcapFinishFailure,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::HotplugDisconnect => "hotplug_disconnect",
            Self::UsbBusy => "usb_busy",
            Self::EnumerationFailed => "enumeration_failed",
            Self::BadConfiguration => "bad_configuration",
            Self::ConfigurationStaleTicket => "configuration_stale_ticket",
            Self::ProtocolOverflow => "protocol_overflow",
            Self::DecodeError => "decode_error",
            Self::QueueOverflow => "queue_overflow",
            Self::StorageStartFailure => "storage_start_failure",
            Self::SlowPreviewConsumer => "slow_preview_consumer",
            Self::FailedPreviewConsumer => "failed_preview_consumer",
            Self::SlowRerunConsumer => "slow_rerun_consumer",
            Self::FailedRerunConsumer => "failed_rerun_consumer",
            Self::StorageDerivedFailure => "storage_derived_failure",
            Self::StoragePiezoFailure => "storage_piezo_failure",
            Self::StorageRawFailure => "storage_raw_failure",
            Self::StorageMcapFinishFailure => "storage_mcap_finish_failure",
        }
    }

    pub const fn ordinal(self) -> u32 {
        match self {
            Self::HotplugDisconnect | Self::UsbBusy | Self::EnumerationFailed => 1,
            Self::BadConfiguration | Self::ConfigurationStaleTicket => 2,
            Self::ProtocolOverflow | Self::DecodeError => 3,
            Self::QueueOverflow | Self::StorageStartFailure => 4,
            Self::SlowPreviewConsumer
            | Self::FailedPreviewConsumer
            | Self::SlowRerunConsumer
            | Self::FailedRerunConsumer => 5,
            Self::StorageDerivedFailure | Self::StoragePiezoFailure => 6,
            Self::StorageRawFailure | Self::StorageMcapFinishFailure => 8,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FaultTarget {
    Wake { actor: ActorId, ordinal: u32 },
    Message { ordinal: u32 },
    Replay { ordinal: u32 },
    Acquisition { ordinal: u32 },
    Supervisor,
    Storage { ordinal: u32 },
}

impl fmt::Display for FaultTarget {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Wake { actor, ordinal } => {
                write!(formatter, "wake actor={} ordinal={ordinal}", actor.raw())
            }
            Self::Message { ordinal } => write!(formatter, "message ordinal={ordinal}"),
            Self::Replay { ordinal } => write!(formatter, "replay ordinal={ordinal}"),
            Self::Acquisition { ordinal } => write!(formatter, "acquisition ordinal={ordinal}"),
            Self::Supervisor => formatter.write_str("supervisor"),
            Self::Storage { ordinal } => write!(formatter, "storage ordinal={ordinal}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageFault {
    NoSpace,
    IoError,
    ShortWrite,
    CrashBeforeSync,
    CrashAfterSync,
    MarkerCleanupFailure,
    StaleCorruptArtifact,
    SourceMutation,
}

impl StorageFault {
    pub const ALL: [Self; 8] = [
        Self::NoSpace,
        Self::IoError,
        Self::ShortWrite,
        Self::CrashBeforeSync,
        Self::CrashAfterSync,
        Self::MarkerCleanupFailure,
        Self::StaleCorruptArtifact,
        Self::SourceMutation,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::NoSpace => "no_space",
            Self::IoError => "io_error",
            Self::ShortWrite => "short_write",
            Self::CrashBeforeSync => "crash_before_sync",
            Self::CrashAfterSync => "crash_after_sync",
            Self::MarkerCleanupFailure => "marker_cleanup_failure",
            Self::StaleCorruptArtifact => "stale_corrupt_artifact",
            Self::SourceMutation => "source_mutation",
        }
    }

    pub const fn ordinal(self) -> u32 {
        match self {
            Self::NoSpace => 1,
            Self::IoError => 2,
            Self::ShortWrite => 3,
            Self::CrashBeforeSync => 4,
            Self::CrashAfterSync => 5,
            Self::MarkerCleanupFailure => 6,
            Self::StaleCorruptArtifact => 7,
            Self::SourceMutation => 8,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayFault {
    MalformedFrame,
    TruncatedFrame,
    OversizedFrame,
    UnknownEnum,
    StaleGeneration,
    DuplicateCommand,
    OutputQueueFull,
    OutputStall,
    OutputEpipe,
    OutputDrainTimeout,
    DiskFailure,
    SourceMutation,
    SourceCorruption,
    LateCompletion,
    ExportTimeout,
    RelocateFailure,
    IndexFailure,
    PreviewError,
}

impl ReplayFault {
    pub const ALL: [Self; 18] = [
        Self::MalformedFrame,
        Self::TruncatedFrame,
        Self::OversizedFrame,
        Self::UnknownEnum,
        Self::StaleGeneration,
        Self::DuplicateCommand,
        Self::OutputQueueFull,
        Self::OutputStall,
        Self::OutputEpipe,
        Self::OutputDrainTimeout,
        Self::DiskFailure,
        Self::SourceMutation,
        Self::SourceCorruption,
        Self::LateCompletion,
        Self::ExportTimeout,
        Self::RelocateFailure,
        Self::IndexFailure,
        Self::PreviewError,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::MalformedFrame => "malformed_frame",
            Self::TruncatedFrame => "truncated_frame",
            Self::OversizedFrame => "oversized_frame",
            Self::UnknownEnum => "unknown_enum",
            Self::StaleGeneration => "stale_generation",
            Self::DuplicateCommand => "duplicate_command",
            Self::OutputQueueFull => "output_queue_full",
            Self::OutputStall => "output_stall",
            Self::OutputEpipe => "output_epipe",
            Self::OutputDrainTimeout => "output_drain_timeout",
            Self::DiskFailure => "disk_failure",
            Self::SourceMutation => "source_mutation",
            Self::SourceCorruption => "source_corruption",
            Self::LateCompletion => "late_completion",
            Self::ExportTimeout => "export_timeout",
            Self::RelocateFailure => "relocate_failure",
            Self::IndexFailure => "index_failure",
            Self::PreviewError => "preview_error",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum FaultSpec {
    DelayWake {
        actor: ActorId,
        ordinal: u32,
        delay_ns: u64,
    },
    StallWake {
        actor: ActorId,
        ordinal: u32,
    },
    DropMessage {
        ordinal: u32,
    },
    DuplicateMessage {
        ordinal: u32,
    },
    CorruptSequence {
        ordinal: u32,
        delta: u32,
    },
    Replay {
        ordinal: u32,
        fault: ReplayFault,
    },
    Acquisition {
        ordinal: u32,
        fault: AcquisitionFault,
    },
    Supervisor {
        fault: SupervisorFault,
    },
    Storage {
        ordinal: u32,
        fault: StorageFault,
    },
}

impl FaultSpec {
    pub const fn target(self) -> FaultTarget {
        match self {
            Self::DelayWake { actor, ordinal, .. } | Self::StallWake { actor, ordinal } => {
                FaultTarget::Wake { actor, ordinal }
            }
            Self::DropMessage { ordinal }
            | Self::DuplicateMessage { ordinal }
            | Self::CorruptSequence { ordinal, .. } => FaultTarget::Message { ordinal },
            Self::Replay { ordinal, .. } => FaultTarget::Replay { ordinal },
            Self::Acquisition { ordinal, .. } => FaultTarget::Acquisition { ordinal },
            Self::Supervisor { .. } => FaultTarget::Supervisor,
            Self::Storage { ordinal, .. } => FaultTarget::Storage { ordinal },
        }
    }

    pub const fn kind_name(self) -> &'static str {
        match self {
            Self::DelayWake { .. } => "delay_wake",
            Self::StallWake { .. } => "stall_wake",
            Self::DropMessage { .. } => "drop_message",
            Self::DuplicateMessage { .. } => "duplicate_message",
            Self::CorruptSequence { .. } => "corrupt_sequence",
            Self::Replay { .. } => "replay_fault",
            Self::Acquisition { .. } => "acquisition_fault",
            Self::Supervisor { .. } => "supervisor_fault",
            Self::Storage { .. } => "storage_fault",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunLimits {
    pub max_steps: u64,
    pub max_virtual_time_ns: u64,
    pub max_pending_wakes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceLimits {
    pub max_records: u64,
    pub max_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioPlan {
    pub plan_version: u32,
    pub scenario: ScenarioId,
    pub limits: RunLimits,
    pub trace: TraceLimits,
    pub faults: Vec<FaultSpec>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanField {
    MaxSteps,
    MaxVirtualTimeNs,
    MaxPendingWakes,
    TraceMaxRecords,
    TraceMaxBytes,
}

impl PlanField {
    pub const fn name(self) -> &'static str {
        match self {
            Self::MaxSteps => "limits.max_steps",
            Self::MaxVirtualTimeNs => "limits.max_virtual_time_ns",
            Self::MaxPendingWakes => "limits.max_pending_wakes",
            Self::TraceMaxRecords => "trace.max_records",
            Self::TraceMaxBytes => "trace.max_bytes",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FaultPlanError {
    ZeroActor,
    ZeroOrdinal,
    ZeroDelay,
    DelayTooLarge { limit: u64 },
    ZeroDelta,
    DuplicateTarget { target: FaultTarget },
}

impl fmt::Display for FaultPlanError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroActor => write!(formatter, "fault actor must be nonzero"),
            Self::ZeroOrdinal => write!(formatter, "fault ordinal must be nonzero"),
            Self::ZeroDelay => write!(formatter, "fault delay_ns must be nonzero"),
            Self::DelayTooLarge { limit } => {
                write!(formatter, "fault delay_ns exceeds maximum {limit}")
            }
            Self::ZeroDelta => write!(formatter, "fault delta must be nonzero"),
            Self::DuplicateTarget { target } => {
                write!(formatter, "duplicate fault target {target}")
            }
        }
    }
}

#[derive(Debug)]
pub enum PlanError {
    InputTooLarge {
        limit: usize,
        actual: usize,
    },
    Syntax(serde_json::Error),
    UnsupportedVersion {
        expected: u32,
        actual: u32,
    },
    UnknownScenario {
        name: String,
    },
    ZeroField {
        field: PlanField,
    },
    BelowMinimum {
        field: PlanField,
        value: u64,
        minimum: u64,
    },
    ExceedsLimit {
        field: PlanField,
        value: u64,
        limit: u64,
    },
    TooManyFaults {
        count: usize,
        limit: usize,
    },
    InvalidFault {
        index: usize,
        error: FaultPlanError,
    },
    CanonicalTooLarge {
        bytes: usize,
        limit: usize,
    },
}

impl fmt::Display for PlanError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InputTooLarge { limit, actual } => {
                write!(
                    formatter,
                    "plan input of {actual} bytes exceeds limit {limit}"
                )
            }
            Self::Syntax(error) => write!(formatter, "plan syntax error: {error}"),
            Self::UnsupportedVersion { expected, actual } => {
                write!(
                    formatter,
                    "unsupported plan version {actual}, expected {expected}"
                )
            }
            Self::UnknownScenario { name } => write!(formatter, "unknown scenario '{name}'"),
            Self::ZeroField { field } => write!(formatter, "{} must be nonzero", field.name()),
            Self::BelowMinimum {
                field,
                value,
                minimum,
            } => write!(
                formatter,
                "{} value {value} is below minimum {minimum}",
                field.name()
            ),
            Self::ExceedsLimit {
                field,
                value,
                limit,
            } => write!(
                formatter,
                "{} value {value} exceeds limit {limit}",
                field.name()
            ),
            Self::TooManyFaults { count, limit } => {
                write!(formatter, "{count} faults exceed limit {limit}")
            }
            Self::InvalidFault { index, error } => {
                write!(formatter, "fault {index} is invalid: {error}")
            }
            Self::CanonicalTooLarge { bytes, limit } => {
                write!(
                    formatter,
                    "canonical plan of {bytes} bytes exceeds limit {limit}"
                )
            }
        }
    }
}

impl std::error::Error for PlanError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Syntax(error) => Some(error),
            _ => None,
        }
    }
}

fn validate_limit(field: PlanField, value: u64, maximum: u64) -> Result<(), PlanError> {
    if value == 0 {
        return Err(PlanError::ZeroField { field });
    }
    if value > maximum {
        return Err(PlanError::ExceedsLimit {
            field,
            value,
            limit: maximum,
        });
    }
    Ok(())
}

fn validate_fault(index: usize, fault: FaultSpec) -> Result<(), PlanError> {
    let invalid = |error| PlanError::InvalidFault { index, error };
    match fault {
        FaultSpec::DelayWake {
            actor,
            ordinal,
            delay_ns,
        } => {
            if actor.raw() == 0 {
                return Err(invalid(FaultPlanError::ZeroActor));
            }
            if ordinal == 0 {
                return Err(invalid(FaultPlanError::ZeroOrdinal));
            }
            if delay_ns == 0 {
                return Err(invalid(FaultPlanError::ZeroDelay));
            }
            if delay_ns > MAX_FAULT_DELAY_NS {
                return Err(invalid(FaultPlanError::DelayTooLarge {
                    limit: MAX_FAULT_DELAY_NS,
                }));
            }
        }
        FaultSpec::StallWake { actor, ordinal } => {
            if actor.raw() == 0 {
                return Err(invalid(FaultPlanError::ZeroActor));
            }
            if ordinal == 0 {
                return Err(invalid(FaultPlanError::ZeroOrdinal));
            }
        }
        FaultSpec::DropMessage { ordinal } | FaultSpec::DuplicateMessage { ordinal } => {
            if ordinal == 0 {
                return Err(invalid(FaultPlanError::ZeroOrdinal));
            }
        }
        FaultSpec::CorruptSequence { ordinal, delta } => {
            if ordinal == 0 {
                return Err(invalid(FaultPlanError::ZeroOrdinal));
            }
            if delta == 0 {
                return Err(invalid(FaultPlanError::ZeroDelta));
            }
        }
        FaultSpec::Replay { ordinal, .. } => {
            if ordinal == 0 {
                return Err(invalid(FaultPlanError::ZeroOrdinal));
            }
        }
        FaultSpec::Acquisition { ordinal, .. } => {
            if ordinal == 0 {
                return Err(invalid(FaultPlanError::ZeroOrdinal));
            }
        }
        FaultSpec::Supervisor { .. } => {}
        FaultSpec::Storage { ordinal, .. } => {
            if ordinal == 0 {
                return Err(invalid(FaultPlanError::ZeroOrdinal));
            }
        }
    }
    Ok(())
}

impl ScenarioPlan {
    pub fn default_for(scenario: ScenarioId) -> Self {
        match scenario {
            ScenarioId::ProtocolPipeline => Self {
                plan_version: PLAN_VERSION,
                scenario,
                limits: RunLimits {
                    max_steps: 512,
                    max_virtual_time_ns: 10_000_000,
                    max_pending_wakes: 64,
                },
                trace: TraceLimits {
                    max_records: 1024,
                    max_bytes: 65_536,
                },
                faults: Vec::new(),
            },
            ScenarioId::AppService => Self {
                plan_version: PLAN_VERSION,
                scenario,
                limits: RunLimits {
                    max_steps: 4096,
                    max_virtual_time_ns: 60_000_000_000,
                    max_pending_wakes: 64,
                },
                trace: TraceLimits {
                    max_records: 4096,
                    max_bytes: 262_144,
                },
                faults: Vec::new(),
            },
            ScenarioId::ReplayWorker => Self {
                plan_version: PLAN_VERSION,
                scenario,
                limits: RunLimits {
                    max_steps: 65_536,
                    max_virtual_time_ns: 60_000_000_000,
                    max_pending_wakes: 512,
                },
                trace: TraceLimits {
                    max_records: 32_768,
                    max_bytes: 4_194_304,
                },
                faults: Vec::new(),
            },
            ScenarioId::AcquisitionRecording => Self {
                plan_version: PLAN_VERSION,
                scenario,
                limits: RunLimits {
                    max_steps: 2_048,
                    max_virtual_time_ns: 5_000_000_000,
                    max_pending_wakes: 64,
                },
                trace: TraceLimits {
                    max_records: 8_192,
                    max_bytes: 1_048_576,
                },
                faults: Vec::new(),
            },
            ScenarioId::SupervisorProcess => Self {
                plan_version: PLAN_VERSION,
                scenario,
                limits: RunLimits {
                    max_steps: 4_096,
                    max_virtual_time_ns: 10_000_000_000,
                    max_pending_wakes: 16,
                },
                trace: TraceLimits {
                    max_records: 8_192,
                    max_bytes: 1_048_576,
                },
                faults: Vec::new(),
            },
            ScenarioId::StorageLifecycle => Self {
                plan_version: PLAN_VERSION,
                scenario,
                limits: RunLimits {
                    max_steps: 512,
                    max_virtual_time_ns: 5_000_000_000,
                    max_pending_wakes: 16,
                },
                trace: TraceLimits {
                    max_records: 8_192,
                    max_bytes: 1_048_576,
                },
                faults: Vec::new(),
            },
        }
    }

    pub fn validate(&self) -> Result<(), PlanError> {
        if self.plan_version != PLAN_VERSION {
            return Err(PlanError::UnsupportedVersion {
                expected: PLAN_VERSION,
                actual: self.plan_version,
            });
        }
        validate_limit(PlanField::MaxSteps, self.limits.max_steps, MAX_STEPS)?;
        validate_limit(
            PlanField::MaxVirtualTimeNs,
            self.limits.max_virtual_time_ns,
            MAX_VIRTUAL_TIME_NS,
        )?;
        validate_limit(
            PlanField::MaxPendingWakes,
            self.limits.max_pending_wakes,
            MAX_PENDING_WAKES,
        )?;
        validate_limit(
            PlanField::TraceMaxRecords,
            self.trace.max_records,
            MAX_TRACE_RECORDS,
        )?;
        validate_limit(
            PlanField::TraceMaxBytes,
            self.trace.max_bytes,
            MAX_TRACE_BYTES,
        )?;
        if self.trace.max_bytes < MIN_TRACE_BYTES {
            return Err(PlanError::BelowMinimum {
                field: PlanField::TraceMaxBytes,
                value: self.trace.max_bytes,
                minimum: MIN_TRACE_BYTES,
            });
        }
        if self.faults.len() > MAX_FAULT_SPECS {
            return Err(PlanError::TooManyFaults {
                count: self.faults.len(),
                limit: MAX_FAULT_SPECS,
            });
        }
        let mut targets = BTreeSet::new();
        for (index, fault) in self.faults.iter().copied().enumerate() {
            validate_fault(index, fault)?;
            let target = fault.target();
            if !targets.insert(target) {
                return Err(PlanError::InvalidFault {
                    index,
                    error: FaultPlanError::DuplicateTarget { target },
                });
            }
        }
        Ok(())
    }

    pub fn canonical_json(&self) -> Result<String, PlanError> {
        self.validate()?;
        let encoded = serde_json::to_string(self).map_err(PlanError::Syntax)?;
        if encoded.len() > MAX_PLAN_CANONICAL_BYTES {
            return Err(PlanError::CanonicalTooLarge {
                bytes: encoded.len(),
                limit: MAX_PLAN_CANONICAL_BYTES,
            });
        }
        Ok(encoded)
    }

    pub fn canonical_bytes(&self) -> Result<Vec<u8>, PlanError> {
        self.canonical_json().map(String::into_bytes)
    }

    pub fn config_hash(&self) -> Result<ConfigHash, PlanError> {
        let bytes = self.canonical_bytes()?;
        Ok(ConfigHash::from_bytes(sha256(&bytes)))
    }

    pub fn from_json_slice(bytes: &[u8]) -> Result<Self, PlanError> {
        if bytes.len() > MAX_PLAN_INPUT_BYTES {
            return Err(PlanError::InputTooLarge {
                limit: MAX_PLAN_INPUT_BYTES,
                actual: bytes.len(),
            });
        }
        let plan: Self = serde_json::from_slice(bytes).map_err(PlanError::Syntax)?;
        plan.validate()?;
        Ok(plan)
    }

    pub fn from_json_str(input: &str) -> Result<Self, PlanError> {
        Self::from_json_slice(input.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FaultPlanError, FaultSpec, FaultTarget, MAX_FAULT_SPECS, MAX_PLAN_INPUT_BYTES, MAX_STEPS,
        MAX_TRACE_RECORDS, MIN_TRACE_BYTES, PLAN_VERSION, PlanError, PlanField, ScenarioId,
        ScenarioPlan,
    };
    use crate::kernel::ActorId;

    #[test]
    fn default_plan_validates_and_round_trips_canonically() {
        let plan = ScenarioPlan::default_for(ScenarioId::ProtocolPipeline);
        plan.validate().unwrap();
        let first = plan.canonical_json().unwrap();
        let second = plan.canonical_json().unwrap();
        assert_eq!(first, second);
        assert!(first.contains("\"scenario\":\"protocol_pipeline\""));
        assert!(first.contains("\"max_steps\":512"));
        let parsed = ScenarioPlan::from_json_str(&first).unwrap();
        assert_eq!(parsed, plan);
        assert_eq!(plan.config_hash().unwrap(), parsed.config_hash().unwrap());
        assert_eq!(
            ScenarioId::parse("protocol_pipeline").unwrap(),
            ScenarioId::ProtocolPipeline
        );
        assert!(matches!(
            ScenarioId::parse("missing"),
            Err(PlanError::UnknownScenario { .. })
        ));
        for scenario in ScenarioId::ALL {
            assert_eq!(ScenarioId::parse(scenario.name()).unwrap(), *scenario);
            let default = ScenarioPlan::default_for(*scenario);
            default.validate().unwrap();
            let canonical = default.canonical_json().unwrap();
            let parsed = ScenarioPlan::from_json_str(&canonical).unwrap();
            assert_eq!(parsed, default);
        }
    }

    #[test]
    fn rejects_oversized_and_malformed_input() {
        let oversized = vec![b' '; MAX_PLAN_INPUT_BYTES + 1];
        assert!(matches!(
            ScenarioPlan::from_json_slice(&oversized),
            Err(PlanError::InputTooLarge { .. })
        ));
        assert!(matches!(
            ScenarioPlan::from_json_str("{"),
            Err(PlanError::Syntax(_))
        ));
        assert!(matches!(
            ScenarioPlan::from_json_str(
                "{\"plan_version\":1,\"scenario\":\"protocol_pipeline\",\"limits\":{\"max_steps\":1,\"max_virtual_time_ns\":1,\"max_pending_wakes\":1},\"trace\":{\"max_records\":1,\"max_bytes\":512},\"faults\":[],\"extra\":1}"
            ),
            Err(PlanError::Syntax(_))
        ));
        assert!(matches!(
            ScenarioPlan::from_json_str(
                "{\"plan_version\":1,\"scenario\":\"protocol_pipeline\",\"limits\":{\"max_steps\":1,\"max_virtual_time_ns\":1,\"max_pending_wakes\":1},\"trace\":{\"max_records\":1,\"max_bytes\":512},\"faults\":[{\"kind\":\"drop_message\",\"ordinal\":1,\"extra\":2}]}"
            ),
            Err(PlanError::Syntax(_))
        ));
    }

    #[test]
    fn rejects_invalid_plan_fields_and_bounds() {
        let mut plan = ScenarioPlan::default_for(ScenarioId::ProtocolPipeline);
        plan.plan_version = PLAN_VERSION + 1;
        assert!(matches!(
            plan.validate(),
            Err(PlanError::UnsupportedVersion { .. })
        ));

        let mut plan = ScenarioPlan::default_for(ScenarioId::ProtocolPipeline);
        plan.limits.max_steps = 0;
        assert!(matches!(
            plan.validate(),
            Err(PlanError::ZeroField {
                field: PlanField::MaxSteps
            })
        ));

        let mut plan = ScenarioPlan::default_for(ScenarioId::ProtocolPipeline);
        plan.limits.max_steps = MAX_STEPS + 1;
        assert!(matches!(
            plan.validate(),
            Err(PlanError::ExceedsLimit {
                field: PlanField::MaxSteps,
                ..
            })
        ));

        let mut plan = ScenarioPlan::default_for(ScenarioId::ProtocolPipeline);
        plan.trace.max_bytes = MIN_TRACE_BYTES - 1;
        assert!(matches!(
            plan.validate(),
            Err(PlanError::BelowMinimum {
                field: PlanField::TraceMaxBytes,
                ..
            })
        ));

        let mut plan = ScenarioPlan::default_for(ScenarioId::ProtocolPipeline);
        plan.trace.max_records = MAX_TRACE_RECORDS + 1;
        assert!(matches!(
            plan.validate(),
            Err(PlanError::ExceedsLimit {
                field: PlanField::TraceMaxRecords,
                ..
            })
        ));

        let mut plan = ScenarioPlan::default_for(ScenarioId::ProtocolPipeline);
        plan.faults = (1..=(MAX_FAULT_SPECS as u32 + 1))
            .map(|ordinal| FaultSpec::DropMessage { ordinal })
            .collect();
        assert!(matches!(
            plan.validate(),
            Err(PlanError::TooManyFaults { .. })
        ));
    }

    #[test]
    fn rejects_invalid_and_duplicate_fault_targets() {
        let actor = ActorId::new(1);
        let cases = [
            (
                FaultSpec::DelayWake {
                    actor: ActorId::new(0),
                    ordinal: 1,
                    delay_ns: 1,
                },
                FaultPlanError::ZeroActor,
            ),
            (
                FaultSpec::StallWake { actor, ordinal: 0 },
                FaultPlanError::ZeroOrdinal,
            ),
            (
                FaultSpec::DropMessage { ordinal: 0 },
                FaultPlanError::ZeroOrdinal,
            ),
            (
                FaultSpec::CorruptSequence {
                    ordinal: 1,
                    delta: 0,
                },
                FaultPlanError::ZeroDelta,
            ),
            (
                FaultSpec::DelayWake {
                    actor,
                    ordinal: 1,
                    delay_ns: 0,
                },
                FaultPlanError::ZeroDelay,
            ),
        ];
        for (fault, expected) in cases {
            let mut plan = ScenarioPlan::default_for(ScenarioId::ProtocolPipeline);
            plan.faults.push(fault);
            match plan.validate() {
                Err(PlanError::InvalidFault { error, .. }) => assert_eq!(error, expected),
                other => panic!("unexpected validation result: {other:?}"),
            }
        }

        let mut plan = ScenarioPlan::default_for(ScenarioId::ProtocolPipeline);
        plan.faults.push(FaultSpec::DelayWake {
            actor,
            ordinal: 1,
            delay_ns: 5,
        });
        plan.faults.push(FaultSpec::StallWake { actor, ordinal: 1 });
        match plan.validate() {
            Err(PlanError::InvalidFault { error, .. }) => assert_eq!(
                error,
                FaultPlanError::DuplicateTarget {
                    target: FaultTarget::Wake { actor, ordinal: 1 }
                }
            ),
            other => panic!("unexpected validation result: {other:?}"),
        }

        let mut plan = ScenarioPlan::default_for(ScenarioId::ProtocolPipeline);
        plan.faults.push(FaultSpec::DropMessage { ordinal: 1 });
        plan.faults.push(FaultSpec::DuplicateMessage { ordinal: 1 });
        assert!(matches!(
            plan.validate(),
            Err(PlanError::InvalidFault { .. })
        ));
    }
}
