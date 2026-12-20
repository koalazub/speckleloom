use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::clock::SimTime;
use crate::kernel::{ActorId, KernelCounters};
use crate::plan::{RunLimits, StorageFault, TraceLimits};
use crate::trace::{
    AcquisitionChannel, AcquisitionPreviewState, AcquisitionRecordingState, AcquisitionTraceEvent,
    ReplayLifecycleState, ReplayOutputTraceEvent, ReplayTraceEvent, StorageTraceEvent,
    StorageTraceOutcome, StorageTracePhase, TraceEventKind, TraceMetadata, TraceRecord, TraceStats,
};
use native_acquisition::{
    RecordingLifecycle, RecordingOutcome, recording_lifecycle_transition_legal,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimulationStatus {
    Running,
    Completed,
    Stalled,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OracleId {
    Protocol,
    Liveness,
    Accounting,
    Bounds,
    Replay,
    Acquisition,
    Storage,
}

impl OracleId {
    pub const ALL: &'static [OracleId] = &[
        Self::Protocol,
        Self::Liveness,
        Self::Accounting,
        Self::Bounds,
        Self::Replay,
        Self::Acquisition,
        Self::Storage,
    ];

    pub const fn code(self) -> u32 {
        match self {
            Self::Protocol => 1,
            Self::Liveness => 2,
            Self::Accounting => 3,
            Self::Bounds => 4,
            Self::Replay => 5,
            Self::Acquisition => 6,
            Self::Storage => 7,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Protocol => "protocol",
            Self::Liveness => "liveness",
            Self::Accounting => "accounting",
            Self::Bounds => "bounds",
            Self::Replay => "replay",
            Self::Acquisition => "acquisition",
            Self::Storage => "storage",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtocolViolation {
    SequenceNotIncreasing {
        actor: ActorId,
        previous: u64,
        current: u64,
    },
    DuplicateIssue {
        actor: ActorId,
        sequence: u64,
    },
    RetryWithoutOutstanding {
        actor: ActorId,
        sequence: u64,
    },
    ServerAcceptedUnknownRequest {
        actor: ActorId,
        sequence: u64,
    },
    DuplicateServerAcceptance {
        actor: ActorId,
        sequence: u64,
    },
    DuplicateAcceptance {
        actor: ActorId,
        sequence: u64,
    },
    AcceptanceWithoutRequest {
        actor: ActorId,
        sequence: u64,
    },
    ResponseForUnacceptedRequest {
        actor: ActorId,
        sequence: u64,
    },
    PayloadMismatch {
        actor: ActorId,
        sequence: u64,
        expected_bytes: u64,
        actual_bytes: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LivenessViolation {
    Stalled {
        outstanding: u64,
        pending_wakes: u64,
    },
    OutstandingRequests {
        count: u64,
    },
    PendingWakes {
        count: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountingViolation {
    MessageBalance {
        sent: u64,
        duplicated: u64,
        delivered: u64,
        dropped: u64,
    },
    ByteBalance {
        sent_bytes: u64,
        duplicated_bytes: u64,
        delivered_bytes: u64,
        dropped_bytes: u64,
    },
    EventBalance {
        scheduled: u64,
        fired: u64,
        canceled: u64,
        pending: u64,
    },
    TraceRecordBalance {
        total: u64,
        stored: u64,
        dropped: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoundsViolation {
    Steps { steps: u64, limit: u64 },
    VirtualTime { time_ns: u64, limit_ns: u64 },
    PendingWakes { peak: u64, limit: u64 },
    TraceRecords { stored: u64, limit: u64 },
    TraceBytes { stored_bytes: u64, limit: u64 },
}

pub const MAX_REPLAY_COMMAND_LATENCY_NS: u64 = 10_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayViolation {
    IllegalLifecycle {
        actor: ActorId,
        from: ReplayLifecycleState,
        to: ReplayLifecycleState,
    },
    TerminalActivity {
        actor: ActorId,
        state: ReplayLifecycleState,
    },
    ExportLifecycle {
        actor: ActorId,
        request_id: u64,
        active: bool,
    },
    FinalizationActiveExport {
        actor: ActorId,
        request_id: u64,
    },
    FinalizationMissingOutputClose {
        actor: ActorId,
    },
    FinalizationUndrained {
        actor: ActorId,
        control_count: u64,
        control_bytes: u64,
        frame_pending: bool,
        piezo_pending: bool,
        lvdt_pending: bool,
    },
    FinalizationOutputFailed {
        actor: ActorId,
    },
    EventCountMismatch {
        actor: ActorId,
        expected: u64,
        actual: u64,
    },
    TriggerCountMismatch {
        actor: ActorId,
        expected: u64,
        actual: u64,
    },
    DiagnosticsSequence {
        actor: ActorId,
        previous: u64,
        current: u64,
    },
    DiagnosticsTotalsRegression {
        actor: ActorId,
    },
    FrameCadence {
        actor: ActorId,
        previous_ns: u64,
        current_ns: u64,
        minimum_ns: u64,
    },
    FrameDroppedRegression {
        actor: ActorId,
        previous: u64,
        current: u64,
    },
    QueueCountLimit {
        actor: ActorId,
        count: u64,
        limit: u64,
    },
    QueueByteLimit {
        actor: ActorId,
        bytes: u64,
        limit: u64,
    },
    QueueAccountingMismatch {
        actor: ActorId,
        expected_count: u64,
        actual_count: u64,
        expected_bytes: u64,
        actual_bytes: u64,
    },
    OutputWrittenUnaccounted {
        actor: ActorId,
    },
    OutputAfterFailure {
        actor: ActorId,
    },
    CommandLatency {
        actor: ActorId,
        sequence: u64,
        elapsed_ns: u64,
        limit_ns: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcquisitionViolation {
    IllegalLifecycle {
        actor: ActorId,
        from: AcquisitionRecordingState,
        to: AcquisitionRecordingState,
    },
    IllegalPreviewLifecycle {
        actor: ActorId,
        from: AcquisitionPreviewState,
        to: AcquisitionPreviewState,
    },
    LosslessEvents {
        admitted: u64,
        finalized: u64,
    },
    LosslessTriggers {
        admitted: u64,
        finalized: u64,
    },
    LosslessPiezo {
        admitted: u64,
        finalized: u64,
    },
    DerivedEvents {
        admitted: u64,
        written: u64,
    },
    DerivedTriggers {
        admitted: u64,
        written: u64,
    },
    DerivedPiezo {
        admitted: u64,
        written: u64,
    },
    RawBlockLoss {
        admitted: u64,
        written: u64,
    },
    ChannelIsolation {
        failed: AcquisitionChannel,
        damaged: AcquisitionChannel,
    },
    ByteBound {
        channel: AcquisitionChannel,
        bytes: u64,
        limit: u64,
    },
    CountBound {
        channel: AcquisitionChannel,
        count: u64,
        limit: u64,
    },
    PreviewCadence {
        previous_ns: u64,
        current_ns: u64,
        minimum_ns: u64,
    },
    FinalizationOrder {
        detail: &'static str,
    },
    FinalizationIncomplete {
        raw_complete: bool,
        derived_complete: bool,
        raw_failed: bool,
        derived_failed: bool,
    },
    MissingFinalization,
    MissingShutdown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageViolation {
    ActivityAfterFinalize,
    DuplicateFinalize,
    UnverifiedFinalize {
        verified: bool,
    },
    MissingFinalize,
    MissingAccounting,
    MissingCrashObservation,
    CrashUnverified {
        verified: bool,
        durable_artifacts: u64,
    },
    AccountCapacityExceeded {
        bytes: u64,
        limit: u64,
    },
    AccountDurableExceedsTotal {
        durable: u64,
        total: u64,
    },
    AccountPeakBelowTotal {
        peak: u64,
        total: u64,
    },
    AccountHandlesExceeded {
        handles: u64,
        limit: u64,
    },
    AccountNodesExceeded {
        nodes: u64,
        limit: u64,
    },
    HistoryTruncated {
        dropped: u64,
    },
    FaultNotVerified {
        fault: StorageFault,
        injected: bool,
        recovered: bool,
        durable_after: bool,
    },
    FaultCountMismatch {
        expected: u64,
        actual: u64,
    },
    MissingPhase {
        phase: StorageTracePhase,
    },
    UnexpectedPhaseOutcome {
        phase: StorageTracePhase,
        outcome: StorageTraceOutcome,
    },
    CrashChannelMismatch {
        expected: u64,
        actual: u64,
    },
    FinalizeChannelMismatch {
        expected: u64,
        actual: u64,
    },
    FaultIsolation {
        faults: u64,
        recovered_channels: u64,
    },
    AccountOpenHandles {
        handles: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OracleViolation {
    Protocol(ProtocolViolation),
    Liveness(LivenessViolation),
    Accounting(AccountingViolation),
    Bounds(BoundsViolation),
    Replay(ReplayViolation),
    Acquisition(AcquisitionViolation),
    Storage(StorageViolation),
}

impl OracleViolation {
    pub const fn family(self) -> &'static str {
        match self {
            Self::Protocol(_) => "protocol",
            Self::Liveness(_) => "liveness",
            Self::Accounting(_) => "accounting",
            Self::Bounds(_) => "bounds",
            Self::Replay(_) => "replay",
            Self::Acquisition(_) => "acquisition",
            Self::Storage(_) => "storage",
        }
    }

    pub const fn canonical_kind(self) -> &'static str {
        match self {
            Self::Protocol(violation) => match violation {
                ProtocolViolation::SequenceNotIncreasing { .. } => {
                    "protocol.sequence_not_increasing"
                }
                ProtocolViolation::DuplicateIssue { .. } => "protocol.duplicate_issue",
                ProtocolViolation::RetryWithoutOutstanding { .. } => {
                    "protocol.retry_without_outstanding"
                }
                ProtocolViolation::ServerAcceptedUnknownRequest { .. } => {
                    "protocol.server_accepted_unknown_request"
                }
                ProtocolViolation::DuplicateServerAcceptance { .. } => {
                    "protocol.duplicate_server_acceptance"
                }
                ProtocolViolation::DuplicateAcceptance { .. } => "protocol.duplicate_acceptance",
                ProtocolViolation::AcceptanceWithoutRequest { .. } => {
                    "protocol.acceptance_without_request"
                }
                ProtocolViolation::ResponseForUnacceptedRequest { .. } => {
                    "protocol.response_for_unaccepted_request"
                }
                ProtocolViolation::PayloadMismatch { .. } => "protocol.payload_mismatch",
            },
            Self::Liveness(violation) => match violation {
                LivenessViolation::Stalled { .. } => "liveness.stalled",
                LivenessViolation::OutstandingRequests { .. } => "liveness.outstanding_requests",
                LivenessViolation::PendingWakes { .. } => "liveness.pending_wakes",
            },
            Self::Accounting(violation) => match violation {
                AccountingViolation::MessageBalance { .. } => "accounting.message_balance",
                AccountingViolation::ByteBalance { .. } => "accounting.byte_balance",
                AccountingViolation::EventBalance { .. } => "accounting.event_balance",
                AccountingViolation::TraceRecordBalance { .. } => "accounting.trace_record_balance",
            },
            Self::Bounds(violation) => match violation {
                BoundsViolation::Steps { .. } => "bounds.steps",
                BoundsViolation::VirtualTime { .. } => "bounds.virtual_time",
                BoundsViolation::PendingWakes { .. } => "bounds.pending_wakes",
                BoundsViolation::TraceRecords { .. } => "bounds.trace_records",
                BoundsViolation::TraceBytes { .. } => "bounds.trace_bytes",
            },
            Self::Replay(violation) => match violation {
                ReplayViolation::IllegalLifecycle { .. } => "replay.illegal_lifecycle",
                ReplayViolation::TerminalActivity { .. } => "replay.terminal_activity",
                ReplayViolation::ExportLifecycle { .. } => "replay.export_lifecycle",
                ReplayViolation::FinalizationActiveExport { .. } => {
                    "replay.finalization_active_export"
                }
                ReplayViolation::FinalizationMissingOutputClose { .. } => {
                    "replay.finalization_missing_output_close"
                }
                ReplayViolation::FinalizationUndrained { .. } => "replay.finalization_undrained",
                ReplayViolation::FinalizationOutputFailed { .. } => {
                    "replay.finalization_output_failed"
                }
                ReplayViolation::EventCountMismatch { .. } => "replay.event_count_mismatch",
                ReplayViolation::TriggerCountMismatch { .. } => "replay.trigger_count_mismatch",
                ReplayViolation::DiagnosticsSequence { .. } => "replay.diagnostics_sequence",
                ReplayViolation::DiagnosticsTotalsRegression { .. } => {
                    "replay.diagnostics_totals_regression"
                }
                ReplayViolation::FrameCadence { .. } => "replay.frame_cadence",
                ReplayViolation::FrameDroppedRegression { .. } => "replay.frame_dropped_regression",
                ReplayViolation::QueueCountLimit { .. } => "replay.queue_count_limit",
                ReplayViolation::QueueByteLimit { .. } => "replay.queue_byte_limit",
                ReplayViolation::QueueAccountingMismatch { .. } => {
                    "replay.queue_accounting_mismatch"
                }
                ReplayViolation::OutputWrittenUnaccounted { .. } => {
                    "replay.output_written_unaccounted"
                }
                ReplayViolation::OutputAfterFailure { .. } => "replay.output_after_failure",
                ReplayViolation::CommandLatency { .. } => "replay.command_latency",
            },
            Self::Acquisition(violation) => match violation {
                AcquisitionViolation::IllegalLifecycle { .. } => "acquisition.illegal_lifecycle",
                AcquisitionViolation::IllegalPreviewLifecycle { .. } => {
                    "acquisition.illegal_preview_lifecycle"
                }
                AcquisitionViolation::LosslessEvents { .. } => "acquisition.lossless_events",
                AcquisitionViolation::LosslessTriggers { .. } => "acquisition.lossless_triggers",
                AcquisitionViolation::LosslessPiezo { .. } => "acquisition.lossless_piezo",
                AcquisitionViolation::DerivedEvents { .. } => "acquisition.derived_events",
                AcquisitionViolation::DerivedTriggers { .. } => "acquisition.derived_triggers",
                AcquisitionViolation::DerivedPiezo { .. } => "acquisition.derived_piezo",
                AcquisitionViolation::RawBlockLoss { .. } => "acquisition.raw_block_loss",
                AcquisitionViolation::ChannelIsolation { .. } => "acquisition.channel_isolation",
                AcquisitionViolation::ByteBound { .. } => "acquisition.byte_bound",
                AcquisitionViolation::CountBound { .. } => "acquisition.count_bound",
                AcquisitionViolation::PreviewCadence { .. } => "acquisition.preview_cadence",
                AcquisitionViolation::FinalizationOrder { .. } => "acquisition.finalization_order",
                AcquisitionViolation::FinalizationIncomplete { .. } => {
                    "acquisition.finalization_incomplete"
                }
                AcquisitionViolation::MissingFinalization => "acquisition.missing_finalization",
                AcquisitionViolation::MissingShutdown => "acquisition.missing_shutdown",
            },
            Self::Storage(violation) => match violation {
                StorageViolation::ActivityAfterFinalize => "storage.activity_after_finalize",
                StorageViolation::DuplicateFinalize => "storage.duplicate_finalize",
                StorageViolation::UnverifiedFinalize { .. } => "storage.unverified_finalize",
                StorageViolation::MissingFinalize => "storage.missing_finalize",
                StorageViolation::MissingAccounting => "storage.missing_accounting",
                StorageViolation::MissingCrashObservation => "storage.missing_crash_observation",
                StorageViolation::CrashUnverified { .. } => "storage.crash_unverified",
                StorageViolation::AccountCapacityExceeded { .. } => {
                    "storage.account_capacity_exceeded"
                }
                StorageViolation::AccountDurableExceedsTotal { .. } => {
                    "storage.account_durable_exceeds_total"
                }
                StorageViolation::AccountPeakBelowTotal { .. } => {
                    "storage.account_peak_below_total"
                }
                StorageViolation::AccountHandlesExceeded { .. } => {
                    "storage.account_handles_exceeded"
                }
                StorageViolation::AccountNodesExceeded { .. } => "storage.account_nodes_exceeded",
                StorageViolation::HistoryTruncated { .. } => "storage.history_truncated",
                StorageViolation::FaultNotVerified { .. } => "storage.fault_not_verified",
                StorageViolation::FaultCountMismatch { .. } => "storage.fault_count_mismatch",
                StorageViolation::MissingPhase { .. } => "storage.missing_phase",
                StorageViolation::UnexpectedPhaseOutcome { .. } => {
                    "storage.unexpected_phase_outcome"
                }
                StorageViolation::CrashChannelMismatch { .. } => "storage.crash_channel_mismatch",
                StorageViolation::FinalizeChannelMismatch { .. } => {
                    "storage.finalize_channel_mismatch"
                }
                StorageViolation::FaultIsolation { .. } => "storage.fault_isolation",
                StorageViolation::AccountOpenHandles { .. } => "storage.account_open_handles",
            },
        }
    }
}

impl fmt::Display for OracleViolation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Protocol(violation) => match violation {
                ProtocolViolation::SequenceNotIncreasing {
                    actor,
                    previous,
                    current,
                } => write!(
                    formatter,
                    "actor {} issued sequence {current} after {previous}",
                    actor.raw()
                ),
                ProtocolViolation::DuplicateIssue { actor, sequence } => write!(
                    formatter,
                    "actor {} issued duplicate sequence {sequence}",
                    actor.raw()
                ),
                ProtocolViolation::RetryWithoutOutstanding { actor, sequence } => write!(
                    formatter,
                    "actor {} retried non-outstanding sequence {sequence}",
                    actor.raw()
                ),
                ProtocolViolation::ServerAcceptedUnknownRequest { actor, sequence } => write!(
                    formatter,
                    "actor {} accepted unissued sequence {sequence}",
                    actor.raw()
                ),
                ProtocolViolation::DuplicateServerAcceptance { actor, sequence } => write!(
                    formatter,
                    "actor {} accepted sequence {sequence} twice",
                    actor.raw()
                ),
                ProtocolViolation::DuplicateAcceptance { actor, sequence } => write!(
                    formatter,
                    "actor {} accepted sequence {sequence} twice",
                    actor.raw()
                ),
                ProtocolViolation::AcceptanceWithoutRequest { actor, sequence } => write!(
                    formatter,
                    "actor {} accepted sequence {sequence} without an outstanding request",
                    actor.raw()
                ),
                ProtocolViolation::ResponseForUnacceptedRequest { actor, sequence } => write!(
                    formatter,
                    "actor {} accepted response for server-unaccepted sequence {sequence}",
                    actor.raw()
                ),
                ProtocolViolation::PayloadMismatch {
                    actor,
                    sequence,
                    expected_bytes,
                    actual_bytes,
                } => write!(
                    formatter,
                    "actor {} sequence {sequence} expected {expected_bytes} bytes, got {actual_bytes}",
                    actor.raw()
                ),
            },
            Self::Liveness(violation) => match violation {
                LivenessViolation::Stalled {
                    outstanding,
                    pending_wakes,
                } => write!(
                    formatter,
                    "scenario stalled with {outstanding} outstanding requests and {pending_wakes} pending wakes"
                ),
                LivenessViolation::OutstandingRequests { count } => {
                    write!(formatter, "completion left {count} outstanding requests")
                }
                LivenessViolation::PendingWakes { count } => {
                    write!(formatter, "completion left {count} pending wakes")
                }
            },
            Self::Accounting(violation) => match violation {
                AccountingViolation::MessageBalance {
                    sent,
                    duplicated,
                    delivered,
                    dropped,
                } => write!(
                    formatter,
                    "message ledger mismatch sent={sent} duplicated={duplicated} delivered={delivered} dropped={dropped}"
                ),
                AccountingViolation::ByteBalance {
                    sent_bytes,
                    duplicated_bytes,
                    delivered_bytes,
                    dropped_bytes,
                } => write!(
                    formatter,
                    "byte ledger mismatch sent={sent_bytes} duplicated={duplicated_bytes} delivered={delivered_bytes} dropped={dropped_bytes}"
                ),
                AccountingViolation::EventBalance {
                    scheduled,
                    fired,
                    canceled,
                    pending,
                } => write!(
                    formatter,
                    "event ledger mismatch scheduled={scheduled} fired={fired} canceled={canceled} pending={pending}"
                ),
                AccountingViolation::TraceRecordBalance {
                    total,
                    stored,
                    dropped,
                } => write!(
                    formatter,
                    "trace record ledger mismatch total={total} stored={stored} dropped={dropped}"
                ),
            },
            Self::Bounds(violation) => match violation {
                BoundsViolation::Steps { steps, limit } => {
                    write!(formatter, "steps {steps} exceed limit {limit}")
                }
                BoundsViolation::VirtualTime { time_ns, limit_ns } => {
                    write!(
                        formatter,
                        "virtual time {time_ns} ns exceeds limit {limit_ns} ns"
                    )
                }
                BoundsViolation::PendingWakes { peak, limit } => {
                    write!(formatter, "pending wake peak {peak} exceeds limit {limit}")
                }
                BoundsViolation::TraceRecords { stored, limit } => {
                    write!(
                        formatter,
                        "stored trace records {stored} exceed limit {limit}"
                    )
                }
                BoundsViolation::TraceBytes {
                    stored_bytes,
                    limit,
                } => write!(
                    formatter,
                    "stored trace bytes {stored_bytes} exceed limit {limit}"
                ),
            },
            Self::Replay(violation) => match violation {
                ReplayViolation::IllegalLifecycle { actor, from, to } => write!(
                    formatter,
                    "actor {} transitioned from {} to {}",
                    actor.raw(),
                    from.name(),
                    to.name()
                ),
                ReplayViolation::TerminalActivity { actor, state } => write!(
                    formatter,
                    "actor {} emitted activity after terminal state {}",
                    actor.raw(),
                    state.name()
                ),
                ReplayViolation::ExportLifecycle {
                    actor,
                    request_id,
                    active,
                } => write!(
                    formatter,
                    "actor {} export request {request_id} violated active={active} lifecycle",
                    actor.raw()
                ),
                ReplayViolation::FinalizationActiveExport { actor, request_id } => write!(
                    formatter,
                    "actor {} finalized with active export {request_id}",
                    actor.raw()
                ),
                ReplayViolation::FinalizationMissingOutputClose { actor } => write!(
                    formatter,
                    "actor {} finalized before output closed",
                    actor.raw()
                ),
                ReplayViolation::FinalizationUndrained {
                    actor,
                    control_count,
                    control_bytes,
                    frame_pending,
                    piezo_pending,
                    lvdt_pending,
                } => write!(
                    formatter,
                    "actor {} finalized with undrained output control_count={control_count} control_bytes={control_bytes} frame_pending={frame_pending} piezo_pending={piezo_pending} lvdt_pending={lvdt_pending}",
                    actor.raw()
                ),
                ReplayViolation::FinalizationOutputFailed { actor } => write!(
                    formatter,
                    "actor {} reported clean finalization with failed output",
                    actor.raw()
                ),
                ReplayViolation::EventCountMismatch {
                    actor,
                    expected,
                    actual,
                } => write!(
                    formatter,
                    "actor {} finalized {actual} events after {expected} accepted",
                    actor.raw()
                ),
                ReplayViolation::TriggerCountMismatch {
                    actor,
                    expected,
                    actual,
                } => write!(
                    formatter,
                    "actor {} finalized {actual} triggers after {expected} accepted",
                    actor.raw()
                ),
                ReplayViolation::DiagnosticsSequence {
                    actor,
                    previous,
                    current,
                } => write!(
                    formatter,
                    "actor {} diagnostics sequence {current} after {previous}",
                    actor.raw()
                ),
                ReplayViolation::DiagnosticsTotalsRegression { actor } => write!(
                    formatter,
                    "actor {} diagnostic totals regressed",
                    actor.raw()
                ),
                ReplayViolation::FrameCadence {
                    actor,
                    previous_ns,
                    current_ns,
                    minimum_ns,
                } => write!(
                    formatter,
                    "actor {} frame at {current_ns} ns followed {previous_ns} ns within minimum {minimum_ns} ns",
                    actor.raw()
                ),
                ReplayViolation::FrameDroppedRegression {
                    actor,
                    previous,
                    current,
                } => write!(
                    formatter,
                    "actor {} dropped frame count regressed from {previous} to {current}",
                    actor.raw()
                ),
                ReplayViolation::QueueCountLimit {
                    actor,
                    count,
                    limit,
                } => write!(
                    formatter,
                    "actor {} output control count {count} exceeds limit {limit}",
                    actor.raw()
                ),
                ReplayViolation::QueueByteLimit {
                    actor,
                    bytes,
                    limit,
                } => write!(
                    formatter,
                    "actor {} output control bytes {bytes} exceed limit {limit}",
                    actor.raw()
                ),
                ReplayViolation::QueueAccountingMismatch {
                    actor,
                    expected_count,
                    actual_count,
                    expected_bytes,
                    actual_bytes,
                } => write!(
                    formatter,
                    "actor {} output queue accounting expected count={expected_count} bytes={expected_bytes} got count={actual_count} bytes={actual_bytes}",
                    actor.raw()
                ),
                ReplayViolation::OutputWrittenUnaccounted { actor } => write!(
                    formatter,
                    "actor {} wrote an unaccounted output packet",
                    actor.raw()
                ),
                ReplayViolation::OutputAfterFailure { actor } => {
                    write!(formatter, "actor {} used failed output", actor.raw())
                }
                ReplayViolation::CommandLatency {
                    actor,
                    sequence,
                    elapsed_ns,
                    limit_ns,
                } => write!(
                    formatter,
                    "actor {} command {sequence} latency {elapsed_ns} ns exceeds {limit_ns} ns",
                    actor.raw()
                ),
            },
            Self::Acquisition(violation) => match violation {
                AcquisitionViolation::IllegalLifecycle { actor, from, to } => write!(
                    formatter,
                    "acquisition actor {} recording lifecycle {} -> {}",
                    actor.raw(),
                    from.name(),
                    to.name()
                ),
                AcquisitionViolation::IllegalPreviewLifecycle { actor, from, to } => write!(
                    formatter,
                    "acquisition actor {} preview lifecycle {} -> {}",
                    actor.raw(),
                    from.name(),
                    to.name()
                ),
                AcquisitionViolation::LosslessEvents {
                    admitted,
                    finalized,
                } => write!(
                    formatter,
                    "admitted {admitted} events but finalized {finalized}"
                ),
                AcquisitionViolation::LosslessTriggers {
                    admitted,
                    finalized,
                } => write!(
                    formatter,
                    "admitted {admitted} triggers but finalized {finalized}"
                ),
                AcquisitionViolation::LosslessPiezo {
                    admitted,
                    finalized,
                } => write!(
                    formatter,
                    "admitted {admitted} piezo samples but finalized {finalized}"
                ),
                AcquisitionViolation::DerivedEvents { admitted, written } => write!(
                    formatter,
                    "admitted {admitted} events but derived MCAP wrote {written}"
                ),
                AcquisitionViolation::DerivedTriggers { admitted, written } => write!(
                    formatter,
                    "admitted {admitted} triggers but derived MCAP wrote {written}"
                ),
                AcquisitionViolation::DerivedPiezo { admitted, written } => write!(
                    formatter,
                    "admitted {admitted} piezo samples but derived MCAP wrote {written}"
                ),
                AcquisitionViolation::RawBlockLoss { admitted, written } => write!(
                    formatter,
                    "admitted {admitted} raw blocks but wrote {written}"
                ),
                AcquisitionViolation::ChannelIsolation { failed, damaged } => write!(
                    formatter,
                    "channel {} failed and damaged {}",
                    failed.name(),
                    damaged.name()
                ),
                AcquisitionViolation::ByteBound {
                    channel,
                    bytes,
                    limit,
                } => write!(
                    formatter,
                    "channel {} retained {bytes} bytes above limit {limit}",
                    channel.name()
                ),
                AcquisitionViolation::CountBound {
                    channel,
                    count,
                    limit,
                } => write!(
                    formatter,
                    "channel {} retained {count} items above limit {limit}",
                    channel.name()
                ),
                AcquisitionViolation::PreviewCadence {
                    previous_ns,
                    current_ns,
                    minimum_ns,
                } => write!(
                    formatter,
                    "preview frame at {current_ns} ns followed {previous_ns} ns within minimum {minimum_ns} ns"
                ),
                AcquisitionViolation::FinalizationOrder { detail } => {
                    write!(formatter, "finalization ordering violated: {detail}")
                }
                AcquisitionViolation::FinalizationIncomplete {
                    raw_complete,
                    derived_complete,
                    raw_failed,
                    derived_failed,
                } => write!(
                    formatter,
                    "finalization incomplete raw_complete={raw_complete} derived_complete={derived_complete} raw_failed={raw_failed} derived_failed={derived_failed}"
                ),
                AcquisitionViolation::MissingFinalization => {
                    formatter.write_str("acquisition scenario completed without finalization")
                }
                AcquisitionViolation::MissingShutdown => {
                    formatter.write_str("acquisition scenario completed without shutdown")
                }
            },
            Self::Storage(violation) => match violation {
                StorageViolation::ActivityAfterFinalize => {
                    formatter.write_str("storage activity occurred after finalization")
                }
                StorageViolation::DuplicateFinalize => {
                    formatter.write_str("storage scenario finalized more than once")
                }
                StorageViolation::UnverifiedFinalize { verified } => write!(
                    formatter,
                    "storage finalization was not verified (verified={verified})"
                ),
                StorageViolation::MissingFinalize => {
                    formatter.write_str("storage scenario completed without finalization")
                }
                StorageViolation::MissingAccounting => {
                    formatter.write_str("storage finalization occurred without accounting")
                }
                StorageViolation::MissingCrashObservation => {
                    formatter.write_str("storage finalization occurred without crash verification")
                }
                StorageViolation::CrashUnverified {
                    verified,
                    durable_artifacts,
                } => write!(
                    formatter,
                    "storage crash verification failed (verified={verified}, durable_artifacts={durable_artifacts})"
                ),
                StorageViolation::AccountCapacityExceeded { bytes, limit } => write!(
                    formatter,
                    "storage owned bytes {bytes} exceed capacity {limit}"
                ),
                StorageViolation::AccountDurableExceedsTotal { durable, total } => write!(
                    formatter,
                    "storage durable bytes {durable} exceed total bytes {total}"
                ),
                StorageViolation::AccountPeakBelowTotal { peak, total } => write!(
                    formatter,
                    "storage peak bytes {peak} are below total bytes {total}"
                ),
                StorageViolation::AccountHandlesExceeded { handles, limit } => write!(
                    formatter,
                    "storage open handles {handles} exceed limit {limit}"
                ),
                StorageViolation::AccountNodesExceeded { nodes, limit } => {
                    write!(formatter, "storage nodes {nodes} exceed limit {limit}")
                }
                StorageViolation::HistoryTruncated { dropped } => {
                    write!(formatter, "storage history dropped {dropped} records")
                }
                StorageViolation::FaultNotVerified {
                    fault,
                    injected,
                    recovered,
                    durable_after,
                } => write!(
                    formatter,
                    "storage fault {} was not verified (injected={injected}, recovered={recovered}, durable_after={durable_after})",
                    fault.name()
                ),
                StorageViolation::FaultCountMismatch { expected, actual } => write!(
                    formatter,
                    "storage finalized {actual} recovered faults after {expected} verified faults"
                ),
                StorageViolation::MissingPhase { phase } => {
                    write!(formatter, "storage phase {} was not observed", phase.name())
                }
                StorageViolation::UnexpectedPhaseOutcome { phase, outcome } => write!(
                    formatter,
                    "storage phase {} ended with outcome {}",
                    phase.name(),
                    outcome.name()
                ),
                StorageViolation::CrashChannelMismatch { expected, actual } => write!(
                    formatter,
                    "storage crash verified {actual} durable artifacts after {expected} completed channels"
                ),
                StorageViolation::FinalizeChannelMismatch { expected, actual } => write!(
                    formatter,
                    "storage finalized {actual} artifacts after {expected} completed channels"
                ),
                StorageViolation::FaultIsolation {
                    faults,
                    recovered_channels,
                } => write!(
                    formatter,
                    "storage recorded {faults} recovered faults with only {recovered_channels} recovered channels"
                ),
                StorageViolation::AccountOpenHandles { handles } => {
                    write!(
                        formatter,
                        "storage accounting retained {handles} open handles"
                    )
                }
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OracleFailure {
    pub oracle: OracleId,
    pub violation: OracleViolation,
    pub at: SimTime,
    pub step: u64,
}

impl OracleFailure {
    pub const fn new(oracle: OracleId, violation: OracleViolation, at: SimTime, step: u64) -> Self {
        Self {
            oracle,
            violation,
            at,
            step,
        }
    }

    pub const fn code(self) -> &'static str {
        self.violation.canonical_kind()
    }
}

impl fmt::Display for OracleFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} oracle failed at {} ns step {}: {}",
            self.oracle.name(),
            self.at.nanoseconds(),
            self.step,
            self.violation
        )
    }
}

impl std::error::Error for OracleFailure {}

#[derive(Clone, Copy, Debug)]
pub struct OracleContext<'a> {
    pub metadata: &'a TraceMetadata,
    pub limits: &'a RunLimits,
    pub trace_limits: &'a TraceLimits,
    pub now: SimTime,
    pub steps: u64,
    pub status: SimulationStatus,
    pub kernel: KernelCounters,
    pub trace: TraceStats,
}

pub trait Oracle {
    fn id(&self) -> OracleId;

    fn observe(
        &mut self,
        record: &TraceRecord,
        context: &OracleContext<'_>,
    ) -> Result<(), OracleFailure>;

    fn finish(&mut self, context: &OracleContext<'_>) -> Result<(), OracleFailure>;

    fn evaluations(&self) -> Vec<(&'static str, u64)> {
        Vec::new()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum OracleEvaluationKind {
    ProtocolRequestIssued,
    ProtocolRequestRetried,
    ProtocolRequestAccepted,
    ProtocolResponseAccepted,
    LivenessRequestIssued,
    LivenessResponseAccepted,
    LivenessCompletionCheck,
    AccountingMessageSent,
    AccountingMessageDuplicated,
    AccountingMessageDelivered,
    AccountingMessageDropped,
    AccountingMessageBalanceCheck,
    AccountingByteBalanceCheck,
    AccountingEventBalanceCheck,
    AccountingTraceBalanceCheck,
    BoundsStepsCheck,
    BoundsVirtualTimeCheck,
    BoundsPendingWakesCheck,
    BoundsTraceRecordsCheck,
    BoundsTraceBytesCheck,
    ReplayLifecycle,
    ReplayLimits,
    ReplayCommandSent,
    ReplayCommandOutcome,
    ReplayDecodeRejected,
    ReplayBatchAccepted,
    ReplayFilterApplied,
    ReplayFrameEmitted,
    ReplayDiagnostics,
    ReplayExport,
    ReplayOutput,
    ReplayRelocation,
    ReplayLoopRestarted,
    ReplayFaultApplied,
    ReplayFinalized,
    AcquisitionCamera,
    AcquisitionConfiguration,
    AcquisitionRecording,
    AcquisitionStartRejected,
    AcquisitionBatch,
    AcquisitionPiezo,
    AcquisitionChannel,
    AcquisitionPreview,
    AcquisitionRerun,
    AcquisitionHotPixel,
    AcquisitionBounds,
    AcquisitionFault,
    AcquisitionFinalize,
    AcquisitionShutdown,
    AcquisitionCompletionCheck,
    StoragePhase,
    StorageCrash,
    StorageFault,
    StorageAccounting,
    StorageFinalize,
    StorageCompletionCheck,
}

impl OracleEvaluationKind {
    const fn name(self) -> &'static str {
        match self {
            Self::ProtocolRequestIssued => "protocol.request_issued",
            Self::ProtocolRequestRetried => "protocol.request_retried",
            Self::ProtocolRequestAccepted => "protocol.request_accepted",
            Self::ProtocolResponseAccepted => "protocol.response_accepted",
            Self::LivenessRequestIssued => "liveness.request_issued",
            Self::LivenessResponseAccepted => "liveness.response_accepted",
            Self::LivenessCompletionCheck => "liveness.completion",
            Self::AccountingMessageSent => "accounting.message_sent",
            Self::AccountingMessageDuplicated => "accounting.message_duplicated",
            Self::AccountingMessageDelivered => "accounting.message_delivered",
            Self::AccountingMessageDropped => "accounting.message_dropped",
            Self::AccountingMessageBalanceCheck => "accounting.message_balance",
            Self::AccountingByteBalanceCheck => "accounting.byte_balance",
            Self::AccountingEventBalanceCheck => "accounting.event_balance",
            Self::AccountingTraceBalanceCheck => "accounting.trace_balance",
            Self::BoundsStepsCheck => "bounds.steps",
            Self::BoundsVirtualTimeCheck => "bounds.virtual_time",
            Self::BoundsPendingWakesCheck => "bounds.pending_wakes",
            Self::BoundsTraceRecordsCheck => "bounds.trace_records",
            Self::BoundsTraceBytesCheck => "bounds.trace_bytes",
            Self::ReplayLifecycle => "replay.lifecycle",
            Self::ReplayLimits => "replay.limits",
            Self::ReplayCommandSent => "replay.command_sent",
            Self::ReplayCommandOutcome => "replay.command_outcome",
            Self::ReplayDecodeRejected => "replay.decode_rejected",
            Self::ReplayBatchAccepted => "replay.batch_accepted",
            Self::ReplayFilterApplied => "replay.filter_applied",
            Self::ReplayFrameEmitted => "replay.frame_emitted",
            Self::ReplayDiagnostics => "replay.diagnostics",
            Self::ReplayExport => "replay.export",
            Self::ReplayOutput => "replay.output",
            Self::ReplayRelocation => "replay.relocation",
            Self::ReplayLoopRestarted => "replay.loop_restarted",
            Self::ReplayFaultApplied => "replay.fault_applied",
            Self::ReplayFinalized => "replay.finalized",
            Self::AcquisitionCamera => "acquisition.camera",
            Self::AcquisitionConfiguration => "acquisition.configuration",
            Self::AcquisitionRecording => "acquisition.recording",
            Self::AcquisitionStartRejected => "acquisition.start_rejected",
            Self::AcquisitionBatch => "acquisition.batch",
            Self::AcquisitionPiezo => "acquisition.piezo",
            Self::AcquisitionChannel => "acquisition.channel",
            Self::AcquisitionPreview => "acquisition.preview",
            Self::AcquisitionRerun => "acquisition.rerun",
            Self::AcquisitionHotPixel => "acquisition.hot_pixel",
            Self::AcquisitionBounds => "acquisition.bounds",
            Self::AcquisitionFault => "acquisition.fault",
            Self::AcquisitionFinalize => "acquisition.finalize",
            Self::AcquisitionShutdown => "acquisition.shutdown",
            Self::AcquisitionCompletionCheck => "acquisition.completion",
            Self::StoragePhase => "storage.phase",
            Self::StorageCrash => "storage.crash",
            Self::StorageFault => "storage.fault",
            Self::StorageAccounting => "storage.accounting",
            Self::StorageFinalize => "storage.finalize",
            Self::StorageCompletionCheck => "storage.completion",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct OracleEvaluation {
    counts: BTreeMap<OracleEvaluationKind, u64>,
}

impl OracleEvaluation {
    fn record(&mut self, kind: OracleEvaluationKind) {
        let entry = self.counts.entry(kind).or_insert(0);
        *entry = entry.saturating_add(1);
    }

    fn snapshot(&self) -> Vec<(&'static str, u64)> {
        self.counts
            .iter()
            .filter_map(|(kind, count)| (*count > 0).then_some((kind.name(), *count)))
            .collect()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OracleExecution {
    observe_calls: BTreeMap<OracleId, u64>,
    finish_calls: BTreeMap<OracleId, u64>,
    evaluations: BTreeMap<OracleId, BTreeMap<&'static str, u64>>,
}

impl OracleExecution {
    pub fn observe_calls(&self, id: OracleId) -> u64 {
        self.observe_calls.get(&id).copied().unwrap_or(0)
    }

    pub fn finish_calls(&self, id: OracleId) -> u64 {
        self.finish_calls.get(&id).copied().unwrap_or(0)
    }

    pub fn total_observe_calls(&self) -> u64 {
        self.observe_calls.values().copied().sum()
    }

    pub fn total_finish_calls(&self) -> u64 {
        self.finish_calls.values().copied().sum()
    }

    pub fn evaluation_count(&self, id: OracleId, kind: &str) -> u64 {
        self.evaluations
            .get(&id)
            .and_then(|entry| entry.get(kind))
            .copied()
            .unwrap_or(0)
    }

    pub fn evaluation_kinds(&self, id: OracleId) -> BTreeSet<&'static str> {
        self.evaluations
            .get(&id)
            .map(|entry| {
                entry
                    .iter()
                    .filter_map(|(kind, count)| (*count > 0).then_some(*kind))
                    .collect::<BTreeSet<&'static str>>()
            })
            .unwrap_or_default()
    }

    pub fn total_evaluations(&self, id: OracleId) -> u64 {
        self.evaluations
            .get(&id)
            .map(|entry| entry.values().copied().sum::<u64>())
            .unwrap_or(0)
    }

    fn replace_evaluations(&mut self, id: OracleId, snapshot: Vec<(&'static str, u64)>) {
        let entry = self.evaluations.entry(id).or_default();
        entry.clear();
        for (kind, count) in snapshot {
            if count > 0 {
                entry.insert(kind, count);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OracleRegistryError {
    DuplicateId { id: OracleId },
}

impl fmt::Display for OracleRegistryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateId { id } => {
                write!(formatter, "oracle '{}' is already registered", id.name())
            }
        }
    }
}

impl std::error::Error for OracleRegistryError {}

pub struct OracleRegistry {
    oracles: BTreeMap<OracleId, Box<dyn Oracle>>,
    execution: OracleExecution,
}

impl OracleRegistry {
    pub fn new() -> Self {
        Self {
            oracles: BTreeMap::new(),
            execution: OracleExecution::default(),
        }
    }

    pub fn standard() -> Self {
        let mut registry = Self::new();
        registry
            .oracles
            .insert(OracleId::Protocol, Box::new(ProtocolOracle::new()));
        registry
            .oracles
            .insert(OracleId::Liveness, Box::new(LivenessOracle::new()));
        registry
            .oracles
            .insert(OracleId::Accounting, Box::new(AccountingOracle::new()));
        registry
            .oracles
            .insert(OracleId::Bounds, Box::new(BoundsOracle::new()));
        registry
            .oracles
            .insert(OracleId::Replay, Box::new(ReplayOracle::new()));
        registry
            .oracles
            .insert(OracleId::Acquisition, Box::new(AcquisitionOracle::new()));
        registry
            .oracles
            .insert(OracleId::Storage, Box::new(StorageOracle::new()));
        registry
    }

    pub fn register(&mut self, oracle: Box<dyn Oracle>) -> Result<(), OracleRegistryError> {
        let id = oracle.id();
        if self.oracles.contains_key(&id) {
            return Err(OracleRegistryError::DuplicateId { id });
        }
        self.oracles.insert(id, oracle);
        Ok(())
    }

    pub fn observe(
        &mut self,
        record: &TraceRecord,
        context: &OracleContext<'_>,
    ) -> Result<(), OracleFailure> {
        let Self { oracles, execution } = self;
        for oracle in oracles.values_mut() {
            let id = oracle.id();
            let entry = execution.observe_calls.entry(id).or_insert(0);
            *entry = entry.saturating_add(1);
            let result = oracle.observe(record, context);
            execution.replace_evaluations(id, oracle.evaluations());
            result?;
        }
        Ok(())
    }

    pub fn finish(&mut self, context: &OracleContext<'_>) -> Result<(), OracleFailure> {
        let Self { oracles, execution } = self;
        for oracle in oracles.values_mut() {
            let id = oracle.id();
            let entry = execution.finish_calls.entry(id).or_insert(0);
            *entry = entry.saturating_add(1);
            let result = oracle.finish(context);
            execution.replace_evaluations(id, oracle.evaluations());
            result?;
        }
        Ok(())
    }

    pub fn execution(&self) -> &OracleExecution {
        &self.execution
    }

    pub fn ids(&self) -> impl Iterator<Item = OracleId> + '_ {
        self.oracles.keys().copied()
    }

    pub fn contains(&self, id: OracleId) -> bool {
        self.oracles.contains_key(&id)
    }

    pub fn len(&self) -> usize {
        self.oracles.len()
    }

    pub fn is_empty(&self) -> bool {
        self.oracles.is_empty()
    }
}

impl Default for OracleRegistry {
    fn default() -> Self {
        Self::new()
    }
}

fn protocol_failure(violation: ProtocolViolation, context: &OracleContext<'_>) -> OracleFailure {
    OracleFailure::new(
        OracleId::Protocol,
        OracleViolation::Protocol(violation),
        context.now,
        context.steps,
    )
}

#[derive(Debug)]
struct ProtocolOracle {
    issued: BTreeSet<u64>,
    outstanding: BTreeMap<u64, u64>,
    accepted: BTreeSet<u64>,
    server_accepted: BTreeSet<u64>,
    last_issued: Option<u64>,
    evaluations: OracleEvaluation,
}

impl ProtocolOracle {
    fn new() -> Self {
        Self {
            issued: BTreeSet::new(),
            outstanding: BTreeMap::new(),
            accepted: BTreeSet::new(),
            server_accepted: BTreeSet::new(),
            last_issued: None,
            evaluations: OracleEvaluation::default(),
        }
    }
}

impl Oracle for ProtocolOracle {
    fn id(&self) -> OracleId {
        OracleId::Protocol
    }

    fn observe(
        &mut self,
        record: &TraceRecord,
        context: &OracleContext<'_>,
    ) -> Result<(), OracleFailure> {
        match record.event {
            TraceEventKind::RequestIssued {
                actor,
                sequence,
                payload_bytes,
            } => {
                self.evaluations
                    .record(OracleEvaluationKind::ProtocolRequestIssued);
                if self.issued.contains(&sequence) {
                    return Err(protocol_failure(
                        ProtocolViolation::DuplicateIssue { actor, sequence },
                        context,
                    ));
                }
                if let Some(previous) = self.last_issued
                    && sequence <= previous
                {
                    return Err(protocol_failure(
                        ProtocolViolation::SequenceNotIncreasing {
                            actor,
                            previous,
                            current: sequence,
                        },
                        context,
                    ));
                }
                self.last_issued = Some(sequence);
                self.issued.insert(sequence);
                self.outstanding.insert(sequence, payload_bytes);
            }
            TraceEventKind::RequestRetried {
                actor, sequence, ..
            } => {
                self.evaluations
                    .record(OracleEvaluationKind::ProtocolRequestRetried);
                if !self.outstanding.contains_key(&sequence) {
                    return Err(protocol_failure(
                        ProtocolViolation::RetryWithoutOutstanding { actor, sequence },
                        context,
                    ));
                }
            }
            TraceEventKind::RequestAccepted {
                actor, sequence, ..
            } => {
                self.evaluations
                    .record(OracleEvaluationKind::ProtocolRequestAccepted);
                if !self.issued.contains(&sequence) {
                    return Err(protocol_failure(
                        ProtocolViolation::ServerAcceptedUnknownRequest { actor, sequence },
                        context,
                    ));
                }
                if !self.server_accepted.insert(sequence) {
                    return Err(protocol_failure(
                        ProtocolViolation::DuplicateServerAcceptance { actor, sequence },
                        context,
                    ));
                }
            }
            TraceEventKind::ResponseAccepted {
                actor,
                sequence,
                payload_bytes,
            } => {
                self.evaluations
                    .record(OracleEvaluationKind::ProtocolResponseAccepted);
                if self.accepted.contains(&sequence) {
                    return Err(protocol_failure(
                        ProtocolViolation::DuplicateAcceptance { actor, sequence },
                        context,
                    ));
                }
                let Some(expected_bytes) = self.outstanding.get(&sequence).copied() else {
                    return Err(protocol_failure(
                        ProtocolViolation::AcceptanceWithoutRequest { actor, sequence },
                        context,
                    ));
                };
                if expected_bytes != payload_bytes {
                    return Err(protocol_failure(
                        ProtocolViolation::PayloadMismatch {
                            actor,
                            sequence,
                            expected_bytes,
                            actual_bytes: payload_bytes,
                        },
                        context,
                    ));
                }
                if !self.server_accepted.contains(&sequence) {
                    return Err(protocol_failure(
                        ProtocolViolation::ResponseForUnacceptedRequest { actor, sequence },
                        context,
                    ));
                }
                self.outstanding.remove(&sequence);
                self.accepted.insert(sequence);
            }
            TraceEventKind::RequestRejected { .. }
            | TraceEventKind::ResponseRejected { .. }
            | TraceEventKind::WakeScheduled { .. }
            | TraceEventKind::WakeCanceled { .. }
            | TraceEventKind::WakeFired { .. }
            | TraceEventKind::FaultInjected { .. }
            | TraceEventKind::MessageSent { .. }
            | TraceEventKind::MessageDelivered { .. }
            | TraceEventKind::MessageDropped { .. }
            | TraceEventKind::MessageDuplicated { .. }
            | TraceEventKind::MessageCorrupted { .. }
            | TraceEventKind::OracleFailed { .. }
            | TraceEventKind::Replay { .. }
            | TraceEventKind::Service { .. }
            | TraceEventKind::Acquisition { .. }
            | TraceEventKind::Supervisor { .. }
            | TraceEventKind::Storage { .. } => {}
        }
        Ok(())
    }

    fn finish(&mut self, _context: &OracleContext<'_>) -> Result<(), OracleFailure> {
        Ok(())
    }

    fn evaluations(&self) -> Vec<(&'static str, u64)> {
        self.evaluations.snapshot()
    }
}

fn liveness_failure(violation: LivenessViolation, context: &OracleContext<'_>) -> OracleFailure {
    OracleFailure::new(
        OracleId::Liveness,
        OracleViolation::Liveness(violation),
        context.now,
        context.steps,
    )
}

#[derive(Debug)]
struct LivenessOracle {
    outstanding: BTreeSet<u64>,
    evaluations: OracleEvaluation,
}

impl LivenessOracle {
    fn new() -> Self {
        Self {
            outstanding: BTreeSet::new(),
            evaluations: OracleEvaluation::default(),
        }
    }
}

impl Oracle for LivenessOracle {
    fn id(&self) -> OracleId {
        OracleId::Liveness
    }

    fn observe(
        &mut self,
        record: &TraceRecord,
        _context: &OracleContext<'_>,
    ) -> Result<(), OracleFailure> {
        match record.event {
            TraceEventKind::RequestIssued { sequence, .. } => {
                self.evaluations
                    .record(OracleEvaluationKind::LivenessRequestIssued);
                self.outstanding.insert(sequence);
            }
            TraceEventKind::ResponseAccepted { sequence, .. } => {
                self.evaluations
                    .record(OracleEvaluationKind::LivenessResponseAccepted);
                self.outstanding.remove(&sequence);
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(&mut self, context: &OracleContext<'_>) -> Result<(), OracleFailure> {
        self.evaluations
            .record(OracleEvaluationKind::LivenessCompletionCheck);
        match context.status {
            SimulationStatus::Stalled => Err(liveness_failure(
                LivenessViolation::Stalled {
                    outstanding: self.outstanding.len() as u64,
                    pending_wakes: context.kernel.pending,
                },
                context,
            )),
            SimulationStatus::Completed => {
                if !self.outstanding.is_empty() {
                    return Err(liveness_failure(
                        LivenessViolation::OutstandingRequests {
                            count: self.outstanding.len() as u64,
                        },
                        context,
                    ));
                }
                if context.kernel.pending != 0 {
                    return Err(liveness_failure(
                        LivenessViolation::PendingWakes {
                            count: context.kernel.pending,
                        },
                        context,
                    ));
                }
                Ok(())
            }
            SimulationStatus::Running | SimulationStatus::Failed => Ok(()),
        }
    }

    fn evaluations(&self) -> Vec<(&'static str, u64)> {
        self.evaluations.snapshot()
    }
}

fn accounting_failure(
    violation: AccountingViolation,
    context: &OracleContext<'_>,
) -> OracleFailure {
    OracleFailure::new(
        OracleId::Accounting,
        OracleViolation::Accounting(violation),
        context.now,
        context.steps,
    )
}

#[derive(Debug, Default)]
struct AccountingOracle {
    sent: u64,
    sent_bytes: u64,
    duplicated: u64,
    duplicated_bytes: u64,
    delivered: u64,
    delivered_bytes: u64,
    dropped: u64,
    dropped_bytes: u64,
    evaluations: OracleEvaluation,
}

impl AccountingOracle {
    fn new() -> Self {
        Self::default()
    }
}

impl Oracle for AccountingOracle {
    fn id(&self) -> OracleId {
        OracleId::Accounting
    }

    fn observe(
        &mut self,
        record: &TraceRecord,
        _context: &OracleContext<'_>,
    ) -> Result<(), OracleFailure> {
        match record.event {
            TraceEventKind::MessageSent { payload_bytes, .. } => {
                self.evaluations
                    .record(OracleEvaluationKind::AccountingMessageSent);
                self.sent = self.sent.saturating_add(1);
                self.sent_bytes = self.sent_bytes.saturating_add(payload_bytes);
            }
            TraceEventKind::MessageDuplicated { payload_bytes, .. } => {
                self.evaluations
                    .record(OracleEvaluationKind::AccountingMessageDuplicated);
                self.duplicated = self.duplicated.saturating_add(1);
                self.duplicated_bytes = self.duplicated_bytes.saturating_add(payload_bytes);
            }
            TraceEventKind::MessageDelivered { payload_bytes, .. } => {
                self.evaluations
                    .record(OracleEvaluationKind::AccountingMessageDelivered);
                self.delivered = self.delivered.saturating_add(1);
                self.delivered_bytes = self.delivered_bytes.saturating_add(payload_bytes);
            }
            TraceEventKind::MessageDropped { payload_bytes, .. } => {
                self.evaluations
                    .record(OracleEvaluationKind::AccountingMessageDropped);
                self.dropped = self.dropped.saturating_add(1);
                self.dropped_bytes = self.dropped_bytes.saturating_add(payload_bytes);
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(&mut self, context: &OracleContext<'_>) -> Result<(), OracleFailure> {
        self.evaluations
            .record(OracleEvaluationKind::AccountingMessageBalanceCheck);
        let expected_messages = self.sent.saturating_add(self.duplicated);
        let observed_messages = self.delivered.saturating_add(self.dropped);
        if expected_messages != observed_messages {
            return Err(accounting_failure(
                AccountingViolation::MessageBalance {
                    sent: self.sent,
                    duplicated: self.duplicated,
                    delivered: self.delivered,
                    dropped: self.dropped,
                },
                context,
            ));
        }
        self.evaluations
            .record(OracleEvaluationKind::AccountingByteBalanceCheck);
        let expected_bytes = self.sent_bytes.saturating_add(self.duplicated_bytes);
        let observed_bytes = self.delivered_bytes.saturating_add(self.dropped_bytes);
        if expected_bytes != observed_bytes {
            return Err(accounting_failure(
                AccountingViolation::ByteBalance {
                    sent_bytes: self.sent_bytes,
                    duplicated_bytes: self.duplicated_bytes,
                    delivered_bytes: self.delivered_bytes,
                    dropped_bytes: self.dropped_bytes,
                },
                context,
            ));
        }
        self.evaluations
            .record(OracleEvaluationKind::AccountingEventBalanceCheck);
        let expected_events = context
            .kernel
            .fired
            .saturating_add(context.kernel.canceled)
            .saturating_add(context.kernel.pending);
        if context.kernel.scheduled != expected_events {
            return Err(accounting_failure(
                AccountingViolation::EventBalance {
                    scheduled: context.kernel.scheduled,
                    fired: context.kernel.fired,
                    canceled: context.kernel.canceled,
                    pending: context.kernel.pending,
                },
                context,
            ));
        }
        self.evaluations
            .record(OracleEvaluationKind::AccountingTraceBalanceCheck);
        let trace_total = context
            .trace
            .stored_records
            .saturating_add(context.trace.dropped_records);
        if context.trace.total_records != trace_total {
            return Err(accounting_failure(
                AccountingViolation::TraceRecordBalance {
                    total: context.trace.total_records,
                    stored: context.trace.stored_records,
                    dropped: context.trace.dropped_records,
                },
                context,
            ));
        }
        Ok(())
    }

    fn evaluations(&self) -> Vec<(&'static str, u64)> {
        self.evaluations.snapshot()
    }
}

fn bounds_failure(violation: BoundsViolation, context: &OracleContext<'_>) -> OracleFailure {
    OracleFailure::new(
        OracleId::Bounds,
        OracleViolation::Bounds(violation),
        context.now,
        context.steps,
    )
}

#[derive(Debug)]
struct BoundsOracle {
    evaluations: OracleEvaluation,
}

impl BoundsOracle {
    fn new() -> Self {
        Self {
            evaluations: OracleEvaluation::default(),
        }
    }
}

impl Oracle for BoundsOracle {
    fn id(&self) -> OracleId {
        OracleId::Bounds
    }

    fn observe(
        &mut self,
        _record: &TraceRecord,
        _context: &OracleContext<'_>,
    ) -> Result<(), OracleFailure> {
        Ok(())
    }

    fn finish(&mut self, context: &OracleContext<'_>) -> Result<(), OracleFailure> {
        self.evaluations
            .record(OracleEvaluationKind::BoundsStepsCheck);
        if context.steps > context.limits.max_steps {
            return Err(bounds_failure(
                BoundsViolation::Steps {
                    steps: context.steps,
                    limit: context.limits.max_steps,
                },
                context,
            ));
        }
        self.evaluations
            .record(OracleEvaluationKind::BoundsVirtualTimeCheck);
        if context.now.nanoseconds() > context.limits.max_virtual_time_ns {
            return Err(bounds_failure(
                BoundsViolation::VirtualTime {
                    time_ns: context.now.nanoseconds(),
                    limit_ns: context.limits.max_virtual_time_ns,
                },
                context,
            ));
        }
        self.evaluations
            .record(OracleEvaluationKind::BoundsPendingWakesCheck);
        if context.kernel.peak_pending > context.limits.max_pending_wakes {
            return Err(bounds_failure(
                BoundsViolation::PendingWakes {
                    peak: context.kernel.peak_pending,
                    limit: context.limits.max_pending_wakes,
                },
                context,
            ));
        }
        self.evaluations
            .record(OracleEvaluationKind::BoundsTraceRecordsCheck);
        if context.trace.stored_records > context.trace_limits.max_records {
            return Err(bounds_failure(
                BoundsViolation::TraceRecords {
                    stored: context.trace.stored_records,
                    limit: context.trace_limits.max_records,
                },
                context,
            ));
        }
        self.evaluations
            .record(OracleEvaluationKind::BoundsTraceBytesCheck);
        if context.trace.stored_bytes > context.trace_limits.max_bytes {
            return Err(bounds_failure(
                BoundsViolation::TraceBytes {
                    stored_bytes: context.trace.stored_bytes,
                    limit: context.trace_limits.max_bytes,
                },
                context,
            ));
        }
        Ok(())
    }

    fn evaluations(&self) -> Vec<(&'static str, u64)> {
        self.evaluations.snapshot()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReplayClosedSnapshot {
    control_count: u64,
    control_bytes: u64,
    frame_pending: bool,
    piezo_pending: bool,
    lvdt_pending: bool,
    failed: bool,
}

#[derive(Debug, Default)]
struct ReplayActorState {
    lifecycle: Option<ReplayLifecycleState>,
    active_export: Option<u64>,
    control_count_limit: Option<u64>,
    control_byte_limit: Option<u64>,
    control_count: u64,
    control_bytes: u64,
    frame_pending: bool,
    piezo_pending: bool,
    lvdt_pending: bool,
    dropped_frames: u64,
    output_failed: bool,
    output_closed: Option<ReplayClosedSnapshot>,
    events_total: u64,
    triggers_total: u64,
    diagnostics_sequence: u64,
    diagnostics_events: u64,
    diagnostics_triggers: u64,
    last_frame_time: Option<SimTime>,
}

fn replay_failure(violation: ReplayViolation, context: &OracleContext<'_>) -> OracleFailure {
    OracleFailure::new(
        OracleId::Replay,
        OracleViolation::Replay(violation),
        context.now,
        context.steps,
    )
}

fn replay_evaluation_kind(event: ReplayTraceEvent) -> OracleEvaluationKind {
    match event {
        ReplayTraceEvent::Lifecycle { .. } => OracleEvaluationKind::ReplayLifecycle,
        ReplayTraceEvent::Limits { .. } => OracleEvaluationKind::ReplayLimits,
        ReplayTraceEvent::CommandSent { .. } => OracleEvaluationKind::ReplayCommandSent,
        ReplayTraceEvent::CommandOutcome { .. } => OracleEvaluationKind::ReplayCommandOutcome,
        ReplayTraceEvent::DecodeRejected { .. } => OracleEvaluationKind::ReplayDecodeRejected,
        ReplayTraceEvent::BatchAccepted { .. } => OracleEvaluationKind::ReplayBatchAccepted,
        ReplayTraceEvent::FilterApplied { .. } => OracleEvaluationKind::ReplayFilterApplied,
        ReplayTraceEvent::FrameEmitted { .. } => OracleEvaluationKind::ReplayFrameEmitted,
        ReplayTraceEvent::Diagnostics { .. } => OracleEvaluationKind::ReplayDiagnostics,
        ReplayTraceEvent::Export { .. } => OracleEvaluationKind::ReplayExport,
        ReplayTraceEvent::Output { .. } => OracleEvaluationKind::ReplayOutput,
        ReplayTraceEvent::Relocation { .. } => OracleEvaluationKind::ReplayRelocation,
        ReplayTraceEvent::LoopRestarted { .. } => OracleEvaluationKind::ReplayLoopRestarted,
        ReplayTraceEvent::FaultApplied { .. } => OracleEvaluationKind::ReplayFaultApplied,
        ReplayTraceEvent::Finalized { .. } => OracleEvaluationKind::ReplayFinalized,
    }
}

fn replay_transition_legal(from: ReplayLifecycleState, to: ReplayLifecycleState) -> bool {
    matches!(
        (from, to),
        (ReplayLifecycleState::Created, ReplayLifecycleState::Ready)
            | (ReplayLifecycleState::Created, ReplayLifecycleState::Failed)
            | (
                ReplayLifecycleState::Created,
                ReplayLifecycleState::Finalizing
            )
            | (ReplayLifecycleState::Ready, ReplayLifecycleState::Playing)
            | (ReplayLifecycleState::Ready, ReplayLifecycleState::Paused)
            | (ReplayLifecycleState::Ready, ReplayLifecycleState::Failed)
            | (
                ReplayLifecycleState::Ready,
                ReplayLifecycleState::Finalizing
            )
            | (ReplayLifecycleState::Playing, ReplayLifecycleState::Paused)
            | (ReplayLifecycleState::Playing, ReplayLifecycleState::Playing)
            | (ReplayLifecycleState::Playing, ReplayLifecycleState::Failed)
            | (
                ReplayLifecycleState::Playing,
                ReplayLifecycleState::Finalizing
            )
            | (ReplayLifecycleState::Paused, ReplayLifecycleState::Playing)
            | (ReplayLifecycleState::Paused, ReplayLifecycleState::Paused)
            | (ReplayLifecycleState::Paused, ReplayLifecycleState::Failed)
            | (
                ReplayLifecycleState::Paused,
                ReplayLifecycleState::Finalizing
            )
            | (
                ReplayLifecycleState::Finalizing,
                ReplayLifecycleState::Finalized
            )
            | (
                ReplayLifecycleState::Finalizing,
                ReplayLifecycleState::Failed
            )
    )
}

#[derive(Debug, Default)]
struct ReplayOracle {
    actors: BTreeMap<ActorId, ReplayActorState>,
    commands_sent: BTreeMap<(ActorId, u64), SimTime>,
    evaluations: OracleEvaluation,
}

impl ReplayOracle {
    fn new() -> Self {
        Self::default()
    }

    fn observe_replay(
        &mut self,
        record: &TraceRecord,
        actor: ActorId,
        event: ReplayTraceEvent,
        context: &OracleContext<'_>,
    ) -> Result<(), OracleFailure> {
        self.evaluations.record(replay_evaluation_kind(event));
        let state = self.actors.entry(actor).or_default();
        if let Some(lifecycle) = state.lifecycle
            && matches!(
                lifecycle,
                ReplayLifecycleState::Finalized | ReplayLifecycleState::Failed
            )
            && !matches!(event, ReplayTraceEvent::Lifecycle { .. })
        {
            return Err(replay_failure(
                ReplayViolation::TerminalActivity {
                    actor,
                    state: lifecycle,
                },
                context,
            ));
        }
        match event {
            ReplayTraceEvent::Lifecycle { state: next } => {
                if let Some(previous) = state.lifecycle {
                    if matches!(
                        previous,
                        ReplayLifecycleState::Finalized | ReplayLifecycleState::Failed
                    ) {
                        return Err(replay_failure(
                            ReplayViolation::TerminalActivity {
                                actor,
                                state: previous,
                            },
                            context,
                        ));
                    }
                    if !replay_transition_legal(previous, next) {
                        return Err(replay_failure(
                            ReplayViolation::IllegalLifecycle {
                                actor,
                                from: previous,
                                to: next,
                            },
                            context,
                        ));
                    }
                }
                if next == ReplayLifecycleState::Finalizing
                    && let Some(request_id) = state.active_export
                {
                    return Err(replay_failure(
                        ReplayViolation::FinalizationActiveExport { actor, request_id },
                        context,
                    ));
                }
                state.lifecycle = Some(next);
            }
            ReplayTraceEvent::Limits {
                control_count_limit,
                control_byte_limit,
                ..
            } => {
                state.control_count_limit = Some(control_count_limit);
                state.control_byte_limit = Some(control_byte_limit);
            }
            ReplayTraceEvent::CommandSent { .. } => {}
            ReplayTraceEvent::CommandOutcome {
                sequence,
                operation,
                ..
            } => {
                if operation == crate::trace::ReplayOperationTrace::ExportClip {
                    return Ok(());
                }
                if let Some(sent_at) = self.commands_sent.get(&(actor, sequence)).copied() {
                    let elapsed_ns = record
                        .time
                        .nanoseconds()
                        .saturating_sub(sent_at.nanoseconds());
                    if elapsed_ns > MAX_REPLAY_COMMAND_LATENCY_NS {
                        return Err(replay_failure(
                            ReplayViolation::CommandLatency {
                                actor,
                                sequence,
                                elapsed_ns,
                                limit_ns: MAX_REPLAY_COMMAND_LATENCY_NS,
                            },
                            context,
                        ));
                    }
                }
            }
            ReplayTraceEvent::DecodeRejected { .. } | ReplayTraceEvent::FaultApplied { .. } => {}
            ReplayTraceEvent::BatchAccepted {
                events, triggers, ..
            } => {
                state.events_total = state.events_total.saturating_add(events);
                state.triggers_total = state.triggers_total.saturating_add(triggers);
            }
            ReplayTraceEvent::FilterApplied { .. } | ReplayTraceEvent::Relocation { .. } => {}
            ReplayTraceEvent::FrameEmitted {
                immediate,
                frame_interval_ns,
                dropped_frames,
                ..
            } => {
                if dropped_frames < state.dropped_frames {
                    return Err(replay_failure(
                        ReplayViolation::FrameDroppedRegression {
                            actor,
                            previous: state.dropped_frames,
                            current: dropped_frames,
                        },
                        context,
                    ));
                }
                if !immediate
                    && frame_interval_ns > 0
                    && let Some(previous) = state.last_frame_time
                {
                    let earliest = previous.nanoseconds().saturating_add(frame_interval_ns);
                    if record.time.nanoseconds() < earliest {
                        return Err(replay_failure(
                            ReplayViolation::FrameCadence {
                                actor,
                                previous_ns: previous.nanoseconds(),
                                current_ns: record.time.nanoseconds(),
                                minimum_ns: frame_interval_ns,
                            },
                            context,
                        ));
                    }
                }
                state.last_frame_time = Some(record.time);
                state.dropped_frames = dropped_frames;
            }
            ReplayTraceEvent::LoopRestarted { .. } => {
                state.last_frame_time = None;
            }
            ReplayTraceEvent::Diagnostics {
                sequence,
                total_events,
                total_triggers,
            } => {
                if sequence <= state.diagnostics_sequence {
                    return Err(replay_failure(
                        ReplayViolation::DiagnosticsSequence {
                            actor,
                            previous: state.diagnostics_sequence,
                            current: sequence,
                        },
                        context,
                    ));
                }
                if total_events < state.diagnostics_events
                    || total_triggers < state.diagnostics_triggers
                {
                    return Err(replay_failure(
                        ReplayViolation::DiagnosticsTotalsRegression { actor },
                        context,
                    ));
                }
                state.diagnostics_sequence = sequence;
                state.diagnostics_events = total_events;
                state.diagnostics_triggers = total_triggers;
            }
            ReplayTraceEvent::Export { request_id, phase } => {
                let active = state.active_export == Some(request_id);
                match phase {
                    crate::trace::ReplayExportTracePhase::Started => {
                        if state.active_export.is_some() {
                            return Err(replay_failure(
                                ReplayViolation::ExportLifecycle {
                                    actor,
                                    request_id,
                                    active: false,
                                },
                                context,
                            ));
                        }
                        state.active_export = Some(request_id);
                    }
                    crate::trace::ReplayExportTracePhase::CancelledRequested
                    | crate::trace::ReplayExportTracePhase::Progress => {
                        if !active {
                            return Err(replay_failure(
                                ReplayViolation::ExportLifecycle {
                                    actor,
                                    request_id,
                                    active,
                                },
                                context,
                            ));
                        }
                    }
                    crate::trace::ReplayExportTracePhase::Completed
                    | crate::trace::ReplayExportTracePhase::Cancelled
                    | crate::trace::ReplayExportTracePhase::Failed => {
                        if !active {
                            return Err(replay_failure(
                                ReplayViolation::ExportLifecycle {
                                    actor,
                                    request_id,
                                    active,
                                },
                                context,
                            ));
                        }
                        state.active_export = None;
                    }
                    crate::trace::ReplayExportTracePhase::LateCompletionIgnored => {}
                }
            }
            ReplayTraceEvent::Output { event } => match event {
                ReplayOutputTraceEvent::Enqueued {
                    kind,
                    bytes,
                    control_count,
                    control_bytes,
                    frame_pending,
                    piezo_pending,
                    lvdt_pending,
                    dropped_frames,
                } => {
                    if state.output_failed {
                        return Err(replay_failure(
                            ReplayViolation::OutputAfterFailure { actor },
                            context,
                        ));
                    }
                    if let Some(limit) = state.control_count_limit
                        && control_count > limit
                    {
                        return Err(replay_failure(
                            ReplayViolation::QueueCountLimit {
                                actor,
                                count: control_count,
                                limit,
                            },
                            context,
                        ));
                    }
                    if let Some(limit) = state.control_byte_limit
                        && control_bytes > limit
                    {
                        return Err(replay_failure(
                            ReplayViolation::QueueByteLimit {
                                actor,
                                bytes: control_bytes,
                                limit,
                            },
                            context,
                        ));
                    }
                    let (expected_count, expected_bytes) = match kind {
                        crate::trace::ReplayOutputTraceKind::Control => (
                            state.control_count.saturating_add(1),
                            state.control_bytes.saturating_add(bytes),
                        ),
                        crate::trace::ReplayOutputTraceKind::Frame
                        | crate::trace::ReplayOutputTraceKind::Piezo
                        | crate::trace::ReplayOutputTraceKind::Lvdt => {
                            (state.control_count, state.control_bytes)
                        }
                    };
                    if control_count != expected_count || control_bytes != expected_bytes {
                        return Err(replay_failure(
                            ReplayViolation::QueueAccountingMismatch {
                                actor,
                                expected_count,
                                actual_count: control_count,
                                expected_bytes,
                                actual_bytes: control_bytes,
                            },
                            context,
                        ));
                    }
                    if dropped_frames < state.dropped_frames {
                        return Err(replay_failure(
                            ReplayViolation::FrameDroppedRegression {
                                actor,
                                previous: state.dropped_frames,
                                current: dropped_frames,
                            },
                            context,
                        ));
                    }
                    state.control_count = control_count;
                    state.control_bytes = control_bytes;
                    state.frame_pending = frame_pending;
                    state.piezo_pending = piezo_pending;
                    state.lvdt_pending = lvdt_pending;
                    state.dropped_frames = dropped_frames;
                }
                ReplayOutputTraceEvent::Discarded {
                    control_count,
                    control_bytes,
                    frame_pending,
                    piezo_pending,
                    lvdt_pending,
                    dropped_frames,
                } => {
                    if dropped_frames < state.dropped_frames {
                        return Err(replay_failure(
                            ReplayViolation::FrameDroppedRegression {
                                actor,
                                previous: state.dropped_frames,
                                current: dropped_frames,
                            },
                            context,
                        ));
                    }
                    state.control_count = control_count;
                    state.control_bytes = control_bytes;
                    state.frame_pending = frame_pending;
                    state.piezo_pending = piezo_pending;
                    state.lvdt_pending = lvdt_pending;
                    state.dropped_frames = dropped_frames;
                }
                ReplayOutputTraceEvent::Written { kind, bytes } => {
                    if state.output_failed {
                        return Err(replay_failure(
                            ReplayViolation::OutputAfterFailure { actor },
                            context,
                        ));
                    }
                    match kind {
                        crate::trace::ReplayOutputTraceKind::Control => {
                            if state.control_count == 0 || state.control_bytes < bytes {
                                return Err(replay_failure(
                                    ReplayViolation::OutputWrittenUnaccounted { actor },
                                    context,
                                ));
                            }
                            state.control_count -= 1;
                            state.control_bytes -= bytes;
                        }
                        crate::trace::ReplayOutputTraceKind::Frame => {
                            if !state.frame_pending {
                                return Err(replay_failure(
                                    ReplayViolation::OutputWrittenUnaccounted { actor },
                                    context,
                                ));
                            }
                            state.frame_pending = false;
                        }
                        crate::trace::ReplayOutputTraceKind::Piezo => {
                            if !state.piezo_pending {
                                return Err(replay_failure(
                                    ReplayViolation::OutputWrittenUnaccounted { actor },
                                    context,
                                ));
                            }
                            state.piezo_pending = false;
                        }
                        crate::trace::ReplayOutputTraceKind::Lvdt => {
                            if !state.lvdt_pending {
                                return Err(replay_failure(
                                    ReplayViolation::OutputWrittenUnaccounted { actor },
                                    context,
                                ));
                            }
                            state.lvdt_pending = false;
                        }
                    }
                }
                ReplayOutputTraceEvent::Closed {
                    control_count,
                    control_bytes,
                    frame_pending,
                    piezo_pending,
                    lvdt_pending,
                    failed,
                } => {
                    state.output_closed = Some(ReplayClosedSnapshot {
                        control_count,
                        control_bytes,
                        frame_pending,
                        piezo_pending,
                        lvdt_pending,
                        failed,
                    });
                    state.control_count = control_count;
                    state.control_bytes = control_bytes;
                    state.frame_pending = frame_pending;
                    state.piezo_pending = piezo_pending;
                    state.lvdt_pending = lvdt_pending;
                    state.output_failed |= failed;
                }
                ReplayOutputTraceEvent::Failed { failure } => {
                    if matches!(
                        failure,
                        crate::trace::ReplayOutputFailureKind::Stalled
                            | crate::trace::ReplayOutputFailureKind::BrokenPipe
                            | crate::trace::ReplayOutputFailureKind::Closed
                    ) {
                        state.output_failed = true;
                    }
                }
            },
            ReplayTraceEvent::Finalized {
                total_events,
                total_triggers,
                outcome,
            } => {
                if let Some(request_id) = state.active_export {
                    return Err(replay_failure(
                        ReplayViolation::FinalizationActiveExport { actor, request_id },
                        context,
                    ));
                }
                let Some(closed) = state.output_closed else {
                    return Err(replay_failure(
                        ReplayViolation::FinalizationMissingOutputClose { actor },
                        context,
                    ));
                };
                if outcome == crate::trace::ReplayFinalizationOutcome::Clean {
                    if state.output_failed || closed.failed {
                        return Err(replay_failure(
                            ReplayViolation::FinalizationOutputFailed { actor },
                            context,
                        ));
                    }
                    if closed.control_count != 0
                        || closed.control_bytes != 0
                        || closed.frame_pending
                        || closed.piezo_pending
                        || closed.lvdt_pending
                    {
                        return Err(replay_failure(
                            ReplayViolation::FinalizationUndrained {
                                actor,
                                control_count: closed.control_count,
                                control_bytes: closed.control_bytes,
                                frame_pending: closed.frame_pending,
                                piezo_pending: closed.piezo_pending,
                                lvdt_pending: closed.lvdt_pending,
                            },
                            context,
                        ));
                    }
                }
                if total_events != state.events_total {
                    return Err(replay_failure(
                        ReplayViolation::EventCountMismatch {
                            actor,
                            expected: state.events_total,
                            actual: total_events,
                        },
                        context,
                    ));
                }
                if total_triggers != state.triggers_total {
                    return Err(replay_failure(
                        ReplayViolation::TriggerCountMismatch {
                            actor,
                            expected: state.triggers_total,
                            actual: total_triggers,
                        },
                        context,
                    ));
                }
            }
        }
        Ok(())
    }
}

impl Oracle for ReplayOracle {
    fn id(&self) -> OracleId {
        OracleId::Replay
    }

    fn observe(
        &mut self,
        record: &TraceRecord,
        context: &OracleContext<'_>,
    ) -> Result<(), OracleFailure> {
        match record.event {
            TraceEventKind::Replay {
                actor,
                event: ReplayTraceEvent::CommandSent { sequence, .. },
            } => {
                self.evaluations
                    .record(OracleEvaluationKind::ReplayCommandSent);
                self.commands_sent.insert((actor, sequence), record.time);
            }
            TraceEventKind::Replay { actor, event } => {
                self.observe_replay(record, actor, event, context)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(&mut self, _context: &OracleContext<'_>) -> Result<(), OracleFailure> {
        Ok(())
    }

    fn evaluations(&self) -> Vec<(&'static str, u64)> {
        self.evaluations.snapshot()
    }
}

fn acquisition_lifecycle(state: AcquisitionRecordingState) -> RecordingLifecycle {
    match state {
        AcquisitionRecordingState::Idle => RecordingLifecycle::Idle,
        AcquisitionRecordingState::Starting => RecordingLifecycle::Starting,
        AcquisitionRecordingState::Recording => RecordingLifecycle::Recording,
        AcquisitionRecordingState::Flushing => RecordingLifecycle::Flushing,
        AcquisitionRecordingState::Completed => RecordingLifecycle::Completed,
        AcquisitionRecordingState::Failed => RecordingLifecycle::Failed {
            outcome: RecordingOutcome::FailedIncomplete,
        },
    }
}

fn acquisition_failure(
    violation: AcquisitionViolation,
    context: &OracleContext<'_>,
) -> OracleFailure {
    OracleFailure::new(
        OracleId::Acquisition,
        OracleViolation::Acquisition(violation),
        context.now,
        context.steps,
    )
}

#[derive(Debug, Default)]
struct AcquisitionOracle {
    recording_lifecycle: Option<AcquisitionRecordingState>,
    preview_lifecycle: Option<AcquisitionPreviewState>,
    last_frame_time: Option<SimTime>,
    admitted_events: u64,
    admitted_triggers: u64,
    admitted_piezo: u64,
    raw_failed: bool,
    derived_failed: bool,
    non_raw_failures: BTreeSet<AcquisitionChannel>,
    isolation_pending: BTreeSet<AcquisitionChannel>,
    saw_activity: bool,
    finalized: bool,
    shutdown: bool,
    evaluations: OracleEvaluation,
}

fn acquisition_evaluation_kind(event: AcquisitionTraceEvent) -> OracleEvaluationKind {
    match event {
        AcquisitionTraceEvent::Camera { .. } => OracleEvaluationKind::AcquisitionCamera,
        AcquisitionTraceEvent::Configuration { .. } => {
            OracleEvaluationKind::AcquisitionConfiguration
        }
        AcquisitionTraceEvent::Recording { .. } => OracleEvaluationKind::AcquisitionRecording,
        AcquisitionTraceEvent::StartRejected { .. } => {
            OracleEvaluationKind::AcquisitionStartRejected
        }
        AcquisitionTraceEvent::Batch { .. } => OracleEvaluationKind::AcquisitionBatch,
        AcquisitionTraceEvent::Piezo { .. } => OracleEvaluationKind::AcquisitionPiezo,
        AcquisitionTraceEvent::Channel { .. } => OracleEvaluationKind::AcquisitionChannel,
        AcquisitionTraceEvent::Preview { .. } => OracleEvaluationKind::AcquisitionPreview,
        AcquisitionTraceEvent::Rerun { .. } => OracleEvaluationKind::AcquisitionRerun,
        AcquisitionTraceEvent::HotPixel { .. } => OracleEvaluationKind::AcquisitionHotPixel,
        AcquisitionTraceEvent::Bounds { .. } => OracleEvaluationKind::AcquisitionBounds,
        AcquisitionTraceEvent::Fault { .. } => OracleEvaluationKind::AcquisitionFault,
        AcquisitionTraceEvent::Finalize { .. } => OracleEvaluationKind::AcquisitionFinalize,
        AcquisitionTraceEvent::Shutdown { .. } => OracleEvaluationKind::AcquisitionShutdown,
    }
}

impl AcquisitionOracle {
    fn new() -> Self {
        Self::default()
    }

    fn observe_acquisition(
        &mut self,
        actor: ActorId,
        event: AcquisitionTraceEvent,
        record: &TraceRecord,
        context: &OracleContext<'_>,
    ) -> Result<(), OracleFailure> {
        self.evaluations.record(acquisition_evaluation_kind(event));
        self.saw_activity = true;
        if self.shutdown {
            return Err(acquisition_failure(
                AcquisitionViolation::FinalizationOrder {
                    detail: "event after shutdown",
                },
                context,
            ));
        }
        match event {
            AcquisitionTraceEvent::Recording { state, .. } => {
                if self.finalized
                    && !matches!(
                        state,
                        AcquisitionRecordingState::Completed | AcquisitionRecordingState::Failed
                    )
                {
                    return Err(acquisition_failure(
                        AcquisitionViolation::FinalizationOrder {
                            detail: "recording activity after finalize",
                        },
                        context,
                    ));
                }
                if let Some(previous) = self.recording_lifecycle
                    && previous != state
                    && !recording_lifecycle_transition_legal(
                        acquisition_lifecycle(previous),
                        acquisition_lifecycle(state),
                    )
                {
                    return Err(acquisition_failure(
                        AcquisitionViolation::IllegalLifecycle {
                            actor,
                            from: previous,
                            to: state,
                        },
                        context,
                    ));
                }
                self.recording_lifecycle = Some(state);
            }
            AcquisitionTraceEvent::Batch {
                events,
                triggers,
                outcome,
                ..
            } => {
                if self.finalized
                    && matches!(
                        outcome,
                        crate::trace::AcquisitionBatchOutcome::Accepted { recorded: true, .. }
                    )
                {
                    return Err(acquisition_failure(
                        AcquisitionViolation::FinalizationOrder {
                            detail: "batch admitted after finalize",
                        },
                        context,
                    ));
                }
                if let crate::trace::AcquisitionBatchOutcome::Accepted { recorded: true, .. } =
                    outcome
                {
                    self.admitted_events = self.admitted_events.saturating_add(events);
                    self.admitted_triggers = self.admitted_triggers.saturating_add(triggers);
                    self.isolation_pending.clear();
                }
            }
            AcquisitionTraceEvent::Piezo { samples, outcome } => {
                if self.finalized
                    && matches!(
                        outcome,
                        crate::trace::AcquisitionPiezoOutcome::RawQueued
                            | crate::trace::AcquisitionPiezoOutcome::DerivedQueued
                    )
                {
                    return Err(acquisition_failure(
                        AcquisitionViolation::FinalizationOrder {
                            detail: "piezo admitted after finalize",
                        },
                        context,
                    ));
                }
                if matches!(
                    outcome,
                    crate::trace::AcquisitionPiezoOutcome::RawQueued
                        | crate::trace::AcquisitionPiezoOutcome::DerivedQueued
                ) {
                    self.admitted_piezo = self.admitted_piezo.saturating_add(samples);
                }
            }
            AcquisitionTraceEvent::Channel { channel, health } => {
                if health == crate::trace::AcquisitionChannelHealth::Failed {
                    match channel {
                        AcquisitionChannel::RawEvidence => {
                            self.raw_failed = true;
                        }
                        AcquisitionChannel::DerivedMcap => {
                            self.derived_failed = true;
                            self.non_raw_failures.insert(channel);
                            self.isolation_pending.insert(channel);
                        }
                        AcquisitionChannel::PiezoSpool => {
                            self.non_raw_failures.insert(channel);
                            self.isolation_pending.insert(channel);
                        }
                        _ => {
                            self.non_raw_failures.insert(channel);
                            self.isolation_pending.insert(channel);
                        }
                    }
                }
                if channel == AcquisitionChannel::RawEvidence
                    && health == crate::trace::AcquisitionChannelHealth::Failed
                    && !self.non_raw_failures.is_empty()
                {
                    let failed = *self
                        .non_raw_failures
                        .iter()
                        .next()
                        .unwrap_or(&AcquisitionChannel::DerivedMcap);
                    return Err(acquisition_failure(
                        AcquisitionViolation::ChannelIsolation {
                            failed,
                            damaged: AcquisitionChannel::RawEvidence,
                        },
                        context,
                    ));
                }
                if (channel == AcquisitionChannel::Rerun || channel == AcquisitionChannel::Preview)
                    && health == crate::trace::AcquisitionChannelHealth::Failed
                {
                    self.non_raw_failures.insert(channel);
                    self.isolation_pending.insert(channel);
                }
            }
            AcquisitionTraceEvent::Preview {
                state,
                interval_ns,
                immediate,
                ..
            } => {
                if state == AcquisitionPreviewState::Frame {
                    if self.preview_lifecycle != Some(AcquisitionPreviewState::Live) {
                        let from = self
                            .preview_lifecycle
                            .unwrap_or(AcquisitionPreviewState::Paused);
                        return Err(acquisition_failure(
                            AcquisitionViolation::IllegalPreviewLifecycle {
                                actor,
                                from,
                                to: AcquisitionPreviewState::Frame,
                            },
                            context,
                        ));
                    }
                    if !immediate
                        && interval_ns > 0
                        && let Some(previous) = self.last_frame_time
                    {
                        let earliest = previous.nanoseconds().saturating_add(interval_ns);
                        if record.time.nanoseconds() < earliest {
                            return Err(acquisition_failure(
                                AcquisitionViolation::PreviewCadence {
                                    previous_ns: previous.nanoseconds(),
                                    current_ns: record.time.nanoseconds(),
                                    minimum_ns: interval_ns,
                                },
                                context,
                            ));
                        }
                    }
                    self.last_frame_time = Some(record.time);
                } else {
                    if let Some(previous) = self.preview_lifecycle {
                        let legal = matches!(
                            (previous, state),
                            (AcquisitionPreviewState::Live, AcquisitionPreviewState::Live)
                                | (
                                    AcquisitionPreviewState::Live,
                                    AcquisitionPreviewState::Paused
                                        | AcquisitionPreviewState::Failed
                                )
                                | (
                                    AcquisitionPreviewState::Paused,
                                    AcquisitionPreviewState::Paused
                                        | AcquisitionPreviewState::Live
                                        | AcquisitionPreviewState::Failed
                                )
                                | (
                                    AcquisitionPreviewState::Failed,
                                    AcquisitionPreviewState::Live
                                )
                        );
                        if !legal {
                            return Err(acquisition_failure(
                                AcquisitionViolation::IllegalPreviewLifecycle {
                                    actor,
                                    from: previous,
                                    to: state,
                                },
                                context,
                            ));
                        }
                    }
                    if self.preview_lifecycle != Some(state) {
                        self.last_frame_time = None;
                    }
                    if state == AcquisitionPreviewState::Paused
                        || state == AcquisitionPreviewState::Failed
                    {
                        self.last_frame_time = None;
                    }
                    self.preview_lifecycle = Some(state);
                }
            }
            AcquisitionTraceEvent::Bounds {
                channel,
                bytes,
                byte_limit,
                count,
                count_limit,
            } => {
                if bytes > byte_limit {
                    return Err(acquisition_failure(
                        AcquisitionViolation::ByteBound {
                            channel,
                            bytes,
                            limit: byte_limit,
                        },
                        context,
                    ));
                }
                if count > count_limit {
                    return Err(acquisition_failure(
                        AcquisitionViolation::CountBound {
                            channel,
                            count,
                            limit: count_limit,
                        },
                        context,
                    ));
                }
            }
            AcquisitionTraceEvent::Finalize {
                raw_complete,
                derived_complete,
                queue_empty,
                admitted_events,
                admitted_triggers,
                admitted_piezo,
                derived_events,
                derived_triggers,
                derived_piezo,
                raw_blocks_admitted,
                raw_blocks_written,
            } => {
                if self.finalized {
                    return Err(acquisition_failure(
                        AcquisitionViolation::FinalizationOrder {
                            detail: "duplicate finalize",
                        },
                        context,
                    ));
                }
                if !queue_empty {
                    return Err(acquisition_failure(
                        AcquisitionViolation::FinalizationOrder {
                            detail: "queue not drained before finalize",
                        },
                        context,
                    ));
                }
                if admitted_events != self.admitted_events {
                    return Err(acquisition_failure(
                        AcquisitionViolation::LosslessEvents {
                            admitted: self.admitted_events,
                            finalized: admitted_events,
                        },
                        context,
                    ));
                }
                if admitted_triggers != self.admitted_triggers {
                    return Err(acquisition_failure(
                        AcquisitionViolation::LosslessTriggers {
                            admitted: self.admitted_triggers,
                            finalized: admitted_triggers,
                        },
                        context,
                    ));
                }
                if admitted_piezo != self.admitted_piezo {
                    return Err(acquisition_failure(
                        AcquisitionViolation::LosslessPiezo {
                            admitted: self.admitted_piezo,
                            finalized: admitted_piezo,
                        },
                        context,
                    ));
                }
                if raw_complete {
                    if raw_blocks_admitted != raw_blocks_written {
                        return Err(acquisition_failure(
                            AcquisitionViolation::RawBlockLoss {
                                admitted: raw_blocks_admitted,
                                written: raw_blocks_written,
                            },
                            context,
                        ));
                    }
                    self.isolation_pending.clear();
                } else if !self.raw_failed {
                    return Err(acquisition_failure(
                        AcquisitionViolation::FinalizationIncomplete {
                            raw_complete,
                            derived_complete,
                            raw_failed: self.raw_failed,
                            derived_failed: self.derived_failed,
                        },
                        context,
                    ));
                } else if !self.isolation_pending.is_empty() {
                    let failed = *self
                        .isolation_pending
                        .iter()
                        .next()
                        .unwrap_or(&AcquisitionChannel::DerivedMcap);
                    return Err(acquisition_failure(
                        AcquisitionViolation::ChannelIsolation {
                            failed,
                            damaged: AcquisitionChannel::RawEvidence,
                        },
                        context,
                    ));
                }
                if derived_complete {
                    if derived_events != admitted_events {
                        return Err(acquisition_failure(
                            AcquisitionViolation::DerivedEvents {
                                admitted: admitted_events,
                                written: derived_events,
                            },
                            context,
                        ));
                    }
                    if derived_triggers != admitted_triggers {
                        return Err(acquisition_failure(
                            AcquisitionViolation::DerivedTriggers {
                                admitted: admitted_triggers,
                                written: derived_triggers,
                            },
                            context,
                        ));
                    }
                    if derived_piezo != admitted_piezo {
                        return Err(acquisition_failure(
                            AcquisitionViolation::DerivedPiezo {
                                admitted: admitted_piezo,
                                written: derived_piezo,
                            },
                            context,
                        ));
                    }
                } else if !self.derived_failed {
                    return Err(acquisition_failure(
                        AcquisitionViolation::FinalizationIncomplete {
                            raw_complete,
                            derived_complete,
                            raw_failed: self.raw_failed,
                            derived_failed: self.derived_failed,
                        },
                        context,
                    ));
                }
                self.finalized = true;
            }
            AcquisitionTraceEvent::Shutdown {
                preview_closed,
                rerun_closed,
                queue_empty,
                ..
            } => {
                if !self.finalized {
                    return Err(acquisition_failure(
                        AcquisitionViolation::FinalizationOrder {
                            detail: "shutdown before finalize",
                        },
                        context,
                    ));
                }
                if !preview_closed || !rerun_closed || !queue_empty {
                    return Err(acquisition_failure(
                        AcquisitionViolation::FinalizationOrder {
                            detail: "shutdown left derived resources open",
                        },
                        context,
                    ));
                }
                self.shutdown = true;
            }
            AcquisitionTraceEvent::Camera { .. }
            | AcquisitionTraceEvent::Configuration { .. }
            | AcquisitionTraceEvent::StartRejected { .. }
            | AcquisitionTraceEvent::Rerun { .. }
            | AcquisitionTraceEvent::HotPixel { .. }
            | AcquisitionTraceEvent::Fault { .. } => {}
        }
        Ok(())
    }
}

impl Oracle for AcquisitionOracle {
    fn id(&self) -> OracleId {
        OracleId::Acquisition
    }

    fn observe(
        &mut self,
        record: &TraceRecord,
        context: &OracleContext<'_>,
    ) -> Result<(), OracleFailure> {
        if let TraceEventKind::Acquisition { actor, event } = record.event {
            self.observe_acquisition(actor, event, record, context)?;
        }
        Ok(())
    }

    fn finish(&mut self, context: &OracleContext<'_>) -> Result<(), OracleFailure> {
        if !self.saw_activity {
            return Ok(());
        }
        self.evaluations
            .record(OracleEvaluationKind::AcquisitionCompletionCheck);
        if !self.finalized {
            return Err(acquisition_failure(
                AcquisitionViolation::MissingFinalization,
                context,
            ));
        }
        if !self.shutdown {
            return Err(acquisition_failure(
                AcquisitionViolation::MissingShutdown,
                context,
            ));
        }
        Ok(())
    }

    fn evaluations(&self) -> Vec<(&'static str, u64)> {
        self.evaluations.snapshot()
    }
}

fn storage_failure(violation: StorageViolation, context: &OracleContext<'_>) -> OracleFailure {
    OracleFailure::new(
        OracleId::Storage,
        OracleViolation::Storage(violation),
        context.now,
        context.steps,
    )
}

const STORAGE_ARTIFACT_PHASES: [StorageTracePhase; 10] = [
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
];

const STORAGE_REQUIRED_PHASES: [StorageTracePhase; 16] = [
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

fn storage_phase_outcome_valid(phase: StorageTracePhase, outcome: StorageTraceOutcome) -> bool {
    match phase {
        StorageTracePhase::RawEvt3
        | StorageTracePhase::McapRecording
        | StorageTracePhase::DerivedMcap
        | StorageTracePhase::NativeRrd
        | StorageTracePhase::StagedRrd
        | StorageTracePhase::ExportDirectory
        | StorageTracePhase::PiezoSpool
        | StorageTracePhase::Settings
        | StorageTracePhase::ReplayIndex
        | StorageTracePhase::ClipExport => {
            matches!(
                outcome,
                StorageTraceOutcome::Completed | StorageTraceOutcome::Recovered
            )
        }
        StorageTracePhase::Quarantine => matches!(outcome, StorageTraceOutcome::Quarantined),
        StorageTracePhase::Prepare
        | StorageTracePhase::CrashRecovery
        | StorageTracePhase::Accounting
        | StorageTracePhase::Finalize => matches!(outcome, StorageTraceOutcome::Completed),
        StorageTracePhase::StorageFault => matches!(
            outcome,
            StorageTraceOutcome::NotRequested | StorageTraceOutcome::Recovered
        ),
    }
}

#[derive(Debug, Default)]
struct StorageOracle {
    saw_activity: bool,
    accounting_seen: bool,
    crash_seen: bool,
    fault_count: u64,
    finalized: bool,
    phases: BTreeMap<StorageTracePhase, StorageTraceOutcome>,
    artifact_phases: BTreeSet<StorageTracePhase>,
    recovered_phases: BTreeSet<StorageTracePhase>,
    evaluations: OracleEvaluation,
}

impl StorageOracle {
    fn new() -> Self {
        Self::default()
    }
}

impl Oracle for StorageOracle {
    fn id(&self) -> OracleId {
        OracleId::Storage
    }

    fn observe(
        &mut self,
        record: &TraceRecord,
        context: &OracleContext<'_>,
    ) -> Result<(), OracleFailure> {
        let TraceEventKind::Storage { event, .. } = record.event else {
            return Ok(());
        };
        self.saw_activity = true;
        if self.finalized {
            let violation = if matches!(event, StorageTraceEvent::Finalize { .. }) {
                StorageViolation::DuplicateFinalize
            } else {
                StorageViolation::ActivityAfterFinalize
            };
            return Err(storage_failure(violation, context));
        }
        match event {
            StorageTraceEvent::Phase { phase, outcome, .. } => {
                self.evaluations.record(OracleEvaluationKind::StoragePhase);
                self.phases.insert(phase, outcome);
                if STORAGE_ARTIFACT_PHASES.contains(&phase)
                    && matches!(
                        outcome,
                        StorageTraceOutcome::Completed | StorageTraceOutcome::Recovered
                    )
                {
                    self.artifact_phases.insert(phase);
                    if outcome == StorageTraceOutcome::Recovered {
                        self.recovered_phases.insert(phase);
                    }
                }
            }
            StorageTraceEvent::Crash {
                verified,
                durable_artifacts,
                ..
            } => {
                self.evaluations.record(OracleEvaluationKind::StorageCrash);
                if !verified || durable_artifacts == 0 {
                    return Err(storage_failure(
                        StorageViolation::CrashUnverified {
                            verified,
                            durable_artifacts,
                        },
                        context,
                    ));
                }
                let expected = self.artifact_phases.len() as u64;
                if durable_artifacts != expected {
                    return Err(storage_failure(
                        StorageViolation::CrashChannelMismatch {
                            expected,
                            actual: durable_artifacts,
                        },
                        context,
                    ));
                }
                self.crash_seen = true;
            }
            StorageTraceEvent::Fault {
                fault,
                injected,
                recovered,
                durable_after,
            } => {
                self.evaluations.record(OracleEvaluationKind::StorageFault);
                if !injected || !recovered || !durable_after {
                    return Err(storage_failure(
                        StorageViolation::FaultNotVerified {
                            fault,
                            injected,
                            recovered,
                            durable_after,
                        },
                        context,
                    ));
                }
                self.fault_count = self.fault_count.saturating_add(1);
            }
            StorageTraceEvent::Accounting {
                total_file_bytes,
                durable_file_bytes,
                peak_file_bytes,
                capacity_bytes,
                open_handles,
                handle_limit,
                nodes,
                node_limit,
                history_dropped,
            } => {
                self.evaluations
                    .record(OracleEvaluationKind::StorageAccounting);
                if total_file_bytes > capacity_bytes {
                    return Err(storage_failure(
                        StorageViolation::AccountCapacityExceeded {
                            bytes: total_file_bytes,
                            limit: capacity_bytes,
                        },
                        context,
                    ));
                }
                if durable_file_bytes > total_file_bytes {
                    return Err(storage_failure(
                        StorageViolation::AccountDurableExceedsTotal {
                            durable: durable_file_bytes,
                            total: total_file_bytes,
                        },
                        context,
                    ));
                }
                if peak_file_bytes < total_file_bytes {
                    return Err(storage_failure(
                        StorageViolation::AccountPeakBelowTotal {
                            peak: peak_file_bytes,
                            total: total_file_bytes,
                        },
                        context,
                    ));
                }
                if open_handles > handle_limit {
                    return Err(storage_failure(
                        StorageViolation::AccountHandlesExceeded {
                            handles: open_handles,
                            limit: handle_limit,
                        },
                        context,
                    ));
                }
                if nodes > node_limit {
                    return Err(storage_failure(
                        StorageViolation::AccountNodesExceeded {
                            nodes,
                            limit: node_limit,
                        },
                        context,
                    ));
                }
                if history_dropped > 0 {
                    return Err(storage_failure(
                        StorageViolation::HistoryTruncated {
                            dropped: history_dropped,
                        },
                        context,
                    ));
                }
                if open_handles != 0 {
                    return Err(storage_failure(
                        StorageViolation::AccountOpenHandles {
                            handles: open_handles,
                        },
                        context,
                    ));
                }
                self.accounting_seen = true;
            }
            StorageTraceEvent::Finalize {
                artifacts,
                faults_recovered,
                verified,
            } => {
                self.evaluations
                    .record(OracleEvaluationKind::StorageFinalize);
                if self.finalized {
                    return Err(storage_failure(
                        StorageViolation::DuplicateFinalize,
                        context,
                    ));
                }
                self.finalized = true;
                if !verified {
                    return Err(storage_failure(
                        StorageViolation::UnverifiedFinalize { verified },
                        context,
                    ));
                }
                for phase in STORAGE_REQUIRED_PHASES {
                    let Some(outcome) = self.phases.get(&phase).copied() else {
                        return Err(storage_failure(
                            StorageViolation::MissingPhase { phase },
                            context,
                        ));
                    };
                    if !storage_phase_outcome_valid(phase, outcome) {
                        return Err(storage_failure(
                            StorageViolation::UnexpectedPhaseOutcome { phase, outcome },
                            context,
                        ));
                    }
                }
                let fault_phase_recovered = self
                    .phases
                    .get(&StorageTracePhase::StorageFault)
                    .is_some_and(|outcome| *outcome == StorageTraceOutcome::Recovered);
                if fault_phase_recovered != (self.fault_count > 0) {
                    return Err(storage_failure(
                        StorageViolation::UnexpectedPhaseOutcome {
                            phase: StorageTracePhase::StorageFault,
                            outcome: self
                                .phases
                                .get(&StorageTracePhase::StorageFault)
                                .copied()
                                .unwrap_or(StorageTraceOutcome::NotRequested),
                        },
                        context,
                    ));
                }
                if !self.accounting_seen {
                    return Err(storage_failure(
                        StorageViolation::MissingAccounting,
                        context,
                    ));
                }
                if !self.crash_seen {
                    return Err(storage_failure(
                        StorageViolation::MissingCrashObservation,
                        context,
                    ));
                }
                if faults_recovered != self.fault_count {
                    return Err(storage_failure(
                        StorageViolation::FaultCountMismatch {
                            expected: self.fault_count,
                            actual: faults_recovered,
                        },
                        context,
                    ));
                }
                let recovered_channels = self.recovered_phases.len() as u64;
                if self.fault_count > 0 && recovered_channels < self.fault_count {
                    return Err(storage_failure(
                        StorageViolation::FaultIsolation {
                            faults: self.fault_count,
                            recovered_channels,
                        },
                        context,
                    ));
                }
                let expected_artifacts = self.artifact_phases.len() as u64;
                if artifacts != expected_artifacts {
                    return Err(storage_failure(
                        StorageViolation::FinalizeChannelMismatch {
                            expected: expected_artifacts,
                            actual: artifacts,
                        },
                        context,
                    ));
                }
            }
        }
        Ok(())
    }

    fn finish(&mut self, context: &OracleContext<'_>) -> Result<(), OracleFailure> {
        if !self.saw_activity {
            return Ok(());
        }
        self.evaluations
            .record(OracleEvaluationKind::StorageCompletionCheck);
        if !self.finalized {
            return Err(storage_failure(StorageViolation::MissingFinalize, context));
        }
        Ok(())
    }

    fn evaluations(&self) -> Vec<(&'static str, u64)> {
        self.evaluations.snapshot()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AccountingOracle, AccountingViolation, BoundsOracle, BoundsViolation, LivenessOracle,
        LivenessViolation, Oracle, OracleContext, OracleFailure, OracleId, OracleRegistry,
        OracleRegistryError, OracleViolation, ProtocolOracle, ProtocolViolation, SimulationStatus,
    };
    use crate::clock::SimTime;
    use crate::digest::{ConfigHash, sha256};
    use crate::kernel::{ActorId, KernelCounters, MessageId};
    use crate::plan::{RunLimits, ScenarioId, TraceLimits};
    use crate::rng::SimSeed;
    use crate::trace::{
        BuildRevision, PROTOCOL_SCHEMA_VERSION, TRACE_SCHEMA_VERSION, TraceEventKind,
        TraceMetadata, TraceRecord, TraceStats,
    };

    fn context<'a>(
        metadata: &'a TraceMetadata,
        limits: &'a RunLimits,
        trace_limits: &'a TraceLimits,
        status: SimulationStatus,
        kernel: KernelCounters,
        trace: TraceStats,
    ) -> OracleContext<'a> {
        OracleContext {
            metadata,
            limits,
            trace_limits,
            now: SimTime::from_nanoseconds(50),
            steps: 3,
            status,
            kernel,
            trace,
        }
    }

    fn metadata() -> TraceMetadata {
        TraceMetadata {
            trace_schema_version: TRACE_SCHEMA_VERSION,
            protocol_schema_version: PROTOCOL_SCHEMA_VERSION,
            scenario: ScenarioId::ProtocolPipeline,
            seed: SimSeed::new(1),
            config_hash: ConfigHash::from_bytes(sha256(b"config")),
            build_revision: BuildRevision::current(),
        }
    }

    fn record(sequence: u64, event: TraceEventKind) -> TraceRecord {
        TraceRecord {
            sequence,
            time: SimTime::from_nanoseconds(sequence),
            event,
        }
    }

    fn base_context<'a>(
        metadata: &'a TraceMetadata,
        limits: &'a RunLimits,
        trace_limits: &'a TraceLimits,
        status: SimulationStatus,
    ) -> OracleContext<'a> {
        context(
            metadata,
            limits,
            trace_limits,
            status,
            KernelCounters {
                scheduled: 3,
                fired: 2,
                canceled: 1,
                pending: 0,
                peak_pending: 1,
            },
            TraceStats {
                total_records: 1,
                stored_records: 1,
                dropped_records: 0,
                stored_bytes: 50,
                dropped_bytes: 0,
            },
        )
    }

    #[test]
    fn protocol_oracle_detects_sequence_duplicate_and_payload_faults() {
        let metadata = metadata();
        let limits = RunLimits {
            max_steps: 100,
            max_virtual_time_ns: 1_000_000,
            max_pending_wakes: 10,
        };
        let trace_limits = TraceLimits {
            max_records: 100,
            max_bytes: 100_000,
        };
        let context = base_context(
            &metadata,
            &limits,
            &trace_limits,
            SimulationStatus::Completed,
        );
        let mut oracle = ProtocolOracle::new();
        let client = ActorId::new(1);
        let server = ActorId::new(2);
        oracle
            .observe(
                &record(
                    1,
                    TraceEventKind::RequestIssued {
                        actor: client,
                        sequence: 1,
                        payload_bytes: 16,
                    },
                ),
                &context,
            )
            .unwrap();
        oracle
            .observe(
                &record(
                    2,
                    TraceEventKind::RequestAccepted {
                        actor: server,
                        sequence: 1,
                        payload_bytes: 16,
                    },
                ),
                &context,
            )
            .unwrap();
        oracle
            .observe(
                &record(
                    3,
                    TraceEventKind::ResponseAccepted {
                        actor: client,
                        sequence: 1,
                        payload_bytes: 16,
                    },
                ),
                &context,
            )
            .unwrap();
        let duplicate = oracle
            .observe(
                &record(
                    4,
                    TraceEventKind::ResponseAccepted {
                        actor: client,
                        sequence: 1,
                        payload_bytes: 16,
                    },
                ),
                &context,
            )
            .unwrap_err();
        assert_eq!(duplicate.oracle, OracleId::Protocol);
        assert_eq!(
            duplicate.violation,
            OracleViolation::Protocol(ProtocolViolation::DuplicateAcceptance {
                actor: client,
                sequence: 1
            })
        );

        let mut sequence_oracle = ProtocolOracle::new();
        sequence_oracle
            .observe(
                &record(
                    1,
                    TraceEventKind::RequestIssued {
                        actor: client,
                        sequence: 2,
                        payload_bytes: 8,
                    },
                ),
                &context,
            )
            .unwrap();
        let regression = sequence_oracle
            .observe(
                &record(
                    2,
                    TraceEventKind::RequestIssued {
                        actor: client,
                        sequence: 1,
                        payload_bytes: 8,
                    },
                ),
                &context,
            )
            .unwrap_err();
        assert_eq!(
            regression.violation,
            OracleViolation::Protocol(ProtocolViolation::SequenceNotIncreasing {
                actor: client,
                previous: 2,
                current: 1
            })
        );
        let duplicate_issue = sequence_oracle
            .observe(
                &record(
                    3,
                    TraceEventKind::RequestIssued {
                        actor: client,
                        sequence: 2,
                        payload_bytes: 8,
                    },
                ),
                &context,
            )
            .unwrap_err();
        assert_eq!(
            duplicate_issue.violation,
            OracleViolation::Protocol(ProtocolViolation::DuplicateIssue {
                actor: client,
                sequence: 2
            })
        );

        let mut payload_oracle = ProtocolOracle::new();
        payload_oracle
            .observe(
                &record(
                    1,
                    TraceEventKind::RequestIssued {
                        actor: client,
                        sequence: 1,
                        payload_bytes: 16,
                    },
                ),
                &context,
            )
            .unwrap();
        payload_oracle
            .observe(
                &record(
                    2,
                    TraceEventKind::RequestAccepted {
                        actor: server,
                        sequence: 1,
                        payload_bytes: 16,
                    },
                ),
                &context,
            )
            .unwrap();
        let mismatch = payload_oracle
            .observe(
                &record(
                    3,
                    TraceEventKind::ResponseAccepted {
                        actor: client,
                        sequence: 1,
                        payload_bytes: 12,
                    },
                ),
                &context,
            )
            .unwrap_err();
        assert_eq!(
            mismatch.violation,
            OracleViolation::Protocol(ProtocolViolation::PayloadMismatch {
                actor: client,
                sequence: 1,
                expected_bytes: 16,
                actual_bytes: 12
            })
        );
        oracle
            .observe(
                &record(
                    5,
                    TraceEventKind::ResponseRejected {
                        actor: client,
                        sequence: 1,
                        rejection: crate::trace::ResponseRejection::DuplicateResponse,
                    },
                ),
                &context,
            )
            .unwrap();
        oracle
            .observe(
                &record(
                    6,
                    TraceEventKind::RequestRejected {
                        actor: server,
                        sequence: 9,
                        rejection: crate::trace::RequestRejection::UnexpectedSequence,
                    },
                ),
                &context,
            )
            .unwrap();
        oracle.finish(&context).unwrap();
    }

    #[test]
    fn liveness_oracle_reports_stalls_outstanding_and_pending_work() {
        let metadata = metadata();
        let limits = RunLimits {
            max_steps: 100,
            max_virtual_time_ns: 1_000_000,
            max_pending_wakes: 10,
        };
        let trace_limits = TraceLimits {
            max_records: 100,
            max_bytes: 100_000,
        };
        let stalled_context =
            base_context(&metadata, &limits, &trace_limits, SimulationStatus::Stalled);
        let mut oracle = LivenessOracle::new();
        oracle
            .observe(
                &record(
                    1,
                    TraceEventKind::RequestIssued {
                        actor: ActorId::new(1),
                        sequence: 1,
                        payload_bytes: 8,
                    },
                ),
                &stalled_context,
            )
            .unwrap();
        let stalled = oracle.finish(&stalled_context).unwrap_err();
        assert_eq!(stalled.oracle, OracleId::Liveness);
        assert_eq!(
            stalled.violation,
            OracleViolation::Liveness(LivenessViolation::Stalled {
                outstanding: 1,
                pending_wakes: 0
            })
        );

        let completed_context = base_context(
            &metadata,
            &limits,
            &trace_limits,
            SimulationStatus::Completed,
        );
        let outstanding = oracle.finish(&completed_context).unwrap_err();
        assert_eq!(
            outstanding.violation,
            OracleViolation::Liveness(LivenessViolation::OutstandingRequests { count: 1 })
        );

        let mut empty = LivenessOracle::new();
        let mut pending_kernel = completed_context.kernel;
        pending_kernel.pending = 2;
        let pending_context = context(
            &metadata,
            &limits,
            &trace_limits,
            SimulationStatus::Completed,
            pending_kernel,
            completed_context.trace,
        );
        let pending = empty.finish(&pending_context).unwrap_err();
        assert_eq!(
            pending.violation,
            OracleViolation::Liveness(LivenessViolation::PendingWakes { count: 2 })
        );
        assert!(empty.finish(&completed_context).is_ok());
    }

    #[test]
    fn accounting_oracle_checks_message_byte_event_and_trace_ledgers() {
        let metadata = metadata();
        let limits = RunLimits {
            max_steps: 100,
            max_virtual_time_ns: 1_000_000,
            max_pending_wakes: 10,
        };
        let trace_limits = TraceLimits {
            max_records: 100,
            max_bytes: 100_000,
        };
        let base = base_context(
            &metadata,
            &limits,
            &trace_limits,
            SimulationStatus::Completed,
        );
        let mut oracle = AccountingOracle::new();
        oracle
            .observe(
                &record(
                    1,
                    TraceEventKind::MessageSent {
                        message_id: MessageId::new(1),
                        from: ActorId::new(1),
                        to: ActorId::new(2),
                        sequence: 1,
                        generation: 1,
                        payload_bytes: 16,
                    },
                ),
                &base,
            )
            .unwrap();
        oracle
            .observe(
                &record(
                    2,
                    TraceEventKind::MessageDropped {
                        message_id: MessageId::new(1),
                        from: ActorId::new(1),
                        to: ActorId::new(2),
                        sequence: 1,
                        payload_bytes: 16,
                    },
                ),
                &base,
            )
            .unwrap();
        oracle.finish(&base).unwrap();

        let mut mismatch = AccountingOracle::new();
        mismatch
            .observe(
                &record(
                    1,
                    TraceEventKind::MessageSent {
                        message_id: MessageId::new(1),
                        from: ActorId::new(1),
                        to: ActorId::new(2),
                        sequence: 1,
                        generation: 1,
                        payload_bytes: 16,
                    },
                ),
                &base,
            )
            .unwrap();
        let balance = mismatch.finish(&base).unwrap_err();
        assert_eq!(
            balance.violation,
            OracleViolation::Accounting(AccountingViolation::MessageBalance {
                sent: 1,
                duplicated: 0,
                delivered: 0,
                dropped: 0
            })
        );

        let mut byte_mismatch = AccountingOracle::new();
        byte_mismatch
            .observe(
                &record(
                    1,
                    TraceEventKind::MessageSent {
                        message_id: MessageId::new(1),
                        from: ActorId::new(1),
                        to: ActorId::new(2),
                        sequence: 1,
                        generation: 1,
                        payload_bytes: 16,
                    },
                ),
                &base,
            )
            .unwrap();
        byte_mismatch
            .observe(
                &record(
                    2,
                    TraceEventKind::MessageDelivered {
                        message_id: MessageId::new(1),
                        from: ActorId::new(1),
                        to: ActorId::new(2),
                        sequence: 1,
                        generation: 1,
                        payload_bytes: 8,
                    },
                ),
                &base,
            )
            .unwrap();
        assert!(matches!(
            byte_mismatch.finish(&base).unwrap_err().violation,
            OracleViolation::Accounting(AccountingViolation::ByteBalance { .. })
        ));

        let bad_events = context(
            &metadata,
            &limits,
            &trace_limits,
            SimulationStatus::Completed,
            KernelCounters {
                scheduled: 4,
                fired: 2,
                canceled: 1,
                pending: 0,
                peak_pending: 1,
            },
            base.trace,
        );
        assert!(matches!(
            AccountingOracle::new()
                .finish(&bad_events)
                .unwrap_err()
                .violation,
            OracleViolation::Accounting(AccountingViolation::EventBalance { .. })
        ));

        let bad_trace = context(
            &metadata,
            &limits,
            &trace_limits,
            SimulationStatus::Completed,
            base.kernel,
            TraceStats {
                total_records: 3,
                stored_records: 1,
                dropped_records: 0,
                stored_bytes: 50,
                dropped_bytes: 0,
            },
        );
        assert!(matches!(
            AccountingOracle::new()
                .finish(&bad_trace)
                .unwrap_err()
                .violation,
            OracleViolation::Accounting(AccountingViolation::TraceRecordBalance { .. })
        ));
    }

    #[test]
    fn bounds_oracle_reports_every_bound_violation() {
        let metadata = metadata();
        let limits = RunLimits {
            max_steps: 2,
            max_virtual_time_ns: 40,
            max_pending_wakes: 1,
        };
        let trace_limits = TraceLimits {
            max_records: 0,
            max_bytes: 40,
        };
        let context = base_context(
            &metadata,
            &limits,
            &trace_limits,
            SimulationStatus::Completed,
        );
        assert!(matches!(
            BoundsOracle::new().finish(&context).unwrap_err().violation,
            OracleViolation::Bounds(BoundsViolation::Steps { .. })
        ));
        let step_ok = RunLimits {
            max_steps: 10,
            ..limits
        };
        let time_context = context_with(&metadata, &step_ok, &trace_limits, context);
        assert!(matches!(
            BoundsOracle::new()
                .finish(&time_context)
                .unwrap_err()
                .violation,
            OracleViolation::Bounds(BoundsViolation::VirtualTime { .. })
        ));
        let time_ok = RunLimits {
            max_virtual_time_ns: 100,
            max_pending_wakes: 0,
            ..step_ok
        };
        let pending_context = context_with(&metadata, &time_ok, &trace_limits, time_context);
        assert!(matches!(
            BoundsOracle::new()
                .finish(&pending_context)
                .unwrap_err()
                .violation,
            OracleViolation::Bounds(BoundsViolation::PendingWakes { .. })
        ));
        let pending_ok = RunLimits {
            max_pending_wakes: 10,
            ..time_ok
        };
        let trace_context = context_with(&metadata, &pending_ok, &trace_limits, pending_context);
        assert!(matches!(
            BoundsOracle::new()
                .finish(&trace_context)
                .unwrap_err()
                .violation,
            OracleViolation::Bounds(BoundsViolation::TraceRecords { .. })
        ));
        let trace_records_ok = TraceLimits {
            max_records: 100,
            max_bytes: 40,
        };
        let trace_payload = context_with(&metadata, &pending_ok, &trace_records_ok, trace_context);
        assert!(matches!(
            BoundsOracle::new()
                .finish(&trace_payload)
                .unwrap_err()
                .violation,
            OracleViolation::Bounds(BoundsViolation::TraceBytes { .. })
        ));
        let trace_ok = TraceLimits {
            max_records: 100,
            max_bytes: 100,
        };
        let passed = context_with(&metadata, &pending_ok, &trace_ok, trace_payload);
        assert!(BoundsOracle::new().finish(&passed).is_ok());
    }

    fn context_with<'a>(
        metadata: &'a TraceMetadata,
        limits: &'a RunLimits,
        trace_limits: &'a TraceLimits,
        previous: OracleContext<'a>,
    ) -> OracleContext<'a> {
        context(
            metadata,
            limits,
            trace_limits,
            previous.status,
            previous.kernel,
            previous.trace,
        )
    }

    struct FailingOracle;

    impl Oracle for FailingOracle {
        fn id(&self) -> OracleId {
            OracleId::Protocol
        }

        fn observe(
            &mut self,
            _record: &TraceRecord,
            context: &OracleContext<'_>,
        ) -> Result<(), OracleFailure> {
            Err(OracleFailure::new(
                OracleId::Protocol,
                OracleViolation::Protocol(ProtocolViolation::DuplicateIssue {
                    actor: ActorId::new(1),
                    sequence: 1,
                }),
                context.now,
                context.steps,
            ))
        }

        fn finish(&mut self, _context: &OracleContext<'_>) -> Result<(), OracleFailure> {
            Ok(())
        }
    }

    #[test]
    fn registry_is_ordered_and_rejects_duplicate_ids() {
        let registry = OracleRegistry::standard();
        assert_eq!(registry.len(), OracleId::ALL.len());
        let ids: Vec<OracleId> = registry.ids().collect();
        assert_eq!(
            ids,
            vec![
                OracleId::Protocol,
                OracleId::Liveness,
                OracleId::Accounting,
                OracleId::Bounds,
                OracleId::Replay,
                OracleId::Acquisition,
                OracleId::Storage
            ]
        );
        assert_eq!(OracleId::Protocol.code(), 1);
        assert_eq!(OracleId::Bounds.code(), 4);
        assert_eq!(OracleId::Replay.code(), 5);
        assert_eq!(OracleId::Acquisition.code(), 6);
        assert_eq!(OracleId::Storage.code(), 7);
        let mut registry = registry;
        assert_eq!(
            registry.register(Box::new(BoundsOracle::new())),
            Err(OracleRegistryError::DuplicateId {
                id: OracleId::Bounds
            })
        );
        let mut custom = OracleRegistry::new();
        custom.register(Box::new(FailingOracle)).unwrap();
        assert!(!custom.is_empty());
        let metadata = metadata();
        let limits = RunLimits {
            max_steps: 10,
            max_virtual_time_ns: 1000,
            max_pending_wakes: 4,
        };
        let trace_limits = TraceLimits {
            max_records: 10,
            max_bytes: 1000,
        };
        let context = base_context(
            &metadata,
            &limits,
            &trace_limits,
            SimulationStatus::Completed,
        );
        let failure = custom
            .observe(
                &record(
                    1,
                    TraceEventKind::ResponseRejected {
                        actor: ActorId::new(1),
                        sequence: 1,
                        rejection: crate::trace::ResponseRejection::UnknownSequence,
                    },
                ),
                &context,
            )
            .unwrap_err();
        assert_eq!(failure.code(), "protocol.duplicate_issue");
    }

    #[test]
    fn storage_oracle_detects_accounting_fault_and_finalization_violations() {
        use super::{StorageOracle, StorageViolation};
        use crate::plan::StorageFault;
        use crate::trace::{StorageTraceEvent, StorageTraceOutcome, StorageTracePhase};
        let metadata = metadata();
        let limits = RunLimits {
            max_steps: 100,
            max_virtual_time_ns: 1_000_000,
            max_pending_wakes: 10,
        };
        let trace_limits = TraceLimits {
            max_records: 100,
            max_bytes: 100_000,
        };
        let context = base_context(
            &metadata,
            &limits,
            &trace_limits,
            SimulationStatus::Completed,
        );
        let actor = ActorId::new(701);
        let event = |sequence: u64, event: StorageTraceEvent| TraceRecord {
            sequence,
            time: SimTime::from_nanoseconds(sequence),
            event: TraceEventKind::Storage { actor, event },
        };
        let capacity_error = StorageOracle::new()
            .observe(
                &event(
                    1,
                    StorageTraceEvent::Accounting {
                        total_file_bytes: 9,
                        durable_file_bytes: 9,
                        peak_file_bytes: 9,
                        capacity_bytes: 8,
                        open_handles: 0,
                        handle_limit: 8,
                        nodes: 1,
                        node_limit: 8,
                        history_dropped: 0,
                    },
                ),
                &context,
            )
            .unwrap_err();
        assert_eq!(
            capacity_error.violation,
            OracleViolation::Storage(StorageViolation::AccountCapacityExceeded {
                bytes: 9,
                limit: 8
            })
        );

        let fault_error = StorageOracle::new()
            .observe(
                &event(
                    1,
                    StorageTraceEvent::Fault {
                        fault: StorageFault::ShortWrite,
                        injected: true,
                        recovered: false,
                        durable_after: true,
                    },
                ),
                &context,
            )
            .unwrap_err();
        assert_eq!(
            fault_error.violation,
            OracleViolation::Storage(StorageViolation::FaultNotVerified {
                fault: StorageFault::ShortWrite,
                injected: true,
                recovered: false,
                durable_after: true,
            })
        );

        let phase_event =
            |phase: StorageTracePhase, outcome: StorageTraceOutcome| StorageTraceEvent::Phase {
                phase,
                outcome,
                bytes: 1,
                entries: 1,
            };
        let mut oracle = StorageOracle::new();
        let mut sequence = 1_u64;
        for (phase, outcome) in [
            (StorageTracePhase::Prepare, StorageTraceOutcome::Completed),
            (StorageTracePhase::RawEvt3, StorageTraceOutcome::Completed),
            (
                StorageTracePhase::McapRecording,
                StorageTraceOutcome::Completed,
            ),
            (
                StorageTracePhase::DerivedMcap,
                StorageTraceOutcome::Recovered,
            ),
            (StorageTracePhase::NativeRrd, StorageTraceOutcome::Completed),
            (StorageTracePhase::StagedRrd, StorageTraceOutcome::Completed),
            (
                StorageTracePhase::ExportDirectory,
                StorageTraceOutcome::Completed,
            ),
            (
                StorageTracePhase::PiezoSpool,
                StorageTraceOutcome::Completed,
            ),
            (StorageTracePhase::Settings, StorageTraceOutcome::Completed),
            (
                StorageTracePhase::ReplayIndex,
                StorageTraceOutcome::Completed,
            ),
            (
                StorageTracePhase::ClipExport,
                StorageTraceOutcome::Completed,
            ),
            (
                StorageTracePhase::Quarantine,
                StorageTraceOutcome::Quarantined,
            ),
            (
                StorageTracePhase::CrashRecovery,
                StorageTraceOutcome::Completed,
            ),
        ] {
            oracle
                .observe(&event(sequence, phase_event(phase, outcome)), &context)
                .unwrap();
            sequence = sequence.saturating_add(1);
        }
        for storage_event in [
            StorageTraceEvent::Crash {
                discarded_handles: 0,
                discarded_files: 0,
                discarded_bytes: 0,
                truncated_files: 0,
                lost_volatile_bytes: 0,
                durable_artifacts: 10,
                verified: true,
            },
            StorageTraceEvent::Fault {
                fault: StorageFault::NoSpace,
                injected: true,
                recovered: true,
                durable_after: true,
            },
            phase_event(
                StorageTracePhase::StorageFault,
                StorageTraceOutcome::Recovered,
            ),
            StorageTraceEvent::Accounting {
                total_file_bytes: 1,
                durable_file_bytes: 1,
                peak_file_bytes: 1,
                capacity_bytes: 8,
                open_handles: 0,
                handle_limit: 8,
                nodes: 1,
                node_limit: 8,
                history_dropped: 0,
            },
            phase_event(
                StorageTracePhase::Accounting,
                StorageTraceOutcome::Completed,
            ),
            phase_event(StorageTracePhase::Finalize, StorageTraceOutcome::Completed),
            StorageTraceEvent::Finalize {
                artifacts: 10,
                faults_recovered: 1,
                verified: true,
            },
        ] {
            oracle
                .observe(&event(sequence, storage_event), &context)
                .unwrap();
            sequence = sequence.saturating_add(1);
        }
        oracle.finish(&context).unwrap();
        let duplicate = oracle
            .observe(
                &event(
                    sequence,
                    StorageTraceEvent::Finalize {
                        artifacts: 10,
                        faults_recovered: 1,
                        verified: true,
                    },
                ),
                &context,
            )
            .unwrap_err();
        assert_eq!(
            duplicate.violation,
            OracleViolation::Storage(StorageViolation::DuplicateFinalize)
        );

        let mut missing = StorageOracle::new();
        missing
            .observe(
                &event(
                    1,
                    StorageTraceEvent::Phase {
                        phase: StorageTracePhase::Finalize,
                        outcome: StorageTraceOutcome::Completed,
                        bytes: 0,
                        entries: 0,
                    },
                ),
                &context,
            )
            .unwrap();
        let missing_error = missing.finish(&context).unwrap_err();
        assert_eq!(
            missing_error.violation,
            OracleViolation::Storage(StorageViolation::MissingFinalize)
        );
    }

    #[test]
    fn storage_oracle_rejects_missing_phases_isolation_and_channel_count_mismatch() {
        use super::{StorageOracle, StorageViolation};
        use crate::plan::StorageFault;
        use crate::trace::{StorageTraceEvent, StorageTraceOutcome, StorageTracePhase};
        let metadata = metadata();
        let limits = RunLimits {
            max_steps: 100,
            max_virtual_time_ns: 1_000_000,
            max_pending_wakes: 10,
        };
        let trace_limits = TraceLimits {
            max_records: 100,
            max_bytes: 100_000,
        };
        let context = base_context(
            &metadata,
            &limits,
            &trace_limits,
            SimulationStatus::Completed,
        );
        let actor = ActorId::new(701);
        let storage_record = |sequence: u64, event: StorageTraceEvent| TraceRecord {
            sequence,
            time: SimTime::from_nanoseconds(sequence),
            event: TraceEventKind::Storage { actor, event },
        };
        let phase =
            |phase: StorageTracePhase, outcome: StorageTraceOutcome| StorageTraceEvent::Phase {
                phase,
                outcome,
                bytes: 1,
                entries: 1,
            };
        let accounting = StorageTraceEvent::Accounting {
            total_file_bytes: 1,
            durable_file_bytes: 1,
            peak_file_bytes: 1,
            capacity_bytes: 8,
            open_handles: 0,
            handle_limit: 8,
            nodes: 1,
            node_limit: 8,
            history_dropped: 0,
        };
        let crash = |durable_artifacts: u64| StorageTraceEvent::Crash {
            discarded_handles: 0,
            discarded_files: 0,
            discarded_bytes: 0,
            truncated_files: 0,
            lost_volatile_bytes: 0,
            durable_artifacts,
            verified: true,
        };
        let base_phases = || {
            let mut events = vec![phase(
                StorageTracePhase::Prepare,
                StorageTraceOutcome::Completed,
            )];
            for artifact in [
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
            ] {
                events.push(phase(artifact, StorageTraceOutcome::Completed));
            }
            events.push(phase(
                StorageTracePhase::Quarantine,
                StorageTraceOutcome::Quarantined,
            ));
            events.push(phase(
                StorageTracePhase::CrashRecovery,
                StorageTraceOutcome::Completed,
            ));
            events
        };
        let observe_all = |events: Vec<StorageTraceEvent>| -> Result<(), OracleFailure> {
            let mut oracle = StorageOracle::new();
            for (index, event) in events.into_iter().enumerate() {
                oracle.observe(&storage_record(index as u64 + 1, event), &context)?;
            }
            oracle.finish(&context)
        };
        let open_handles = StorageOracle::new()
            .observe(
                &storage_record(
                    1,
                    StorageTraceEvent::Accounting {
                        total_file_bytes: 1,
                        durable_file_bytes: 1,
                        peak_file_bytes: 1,
                        capacity_bytes: 8,
                        open_handles: 2,
                        handle_limit: 8,
                        nodes: 1,
                        node_limit: 8,
                        history_dropped: 0,
                    },
                ),
                &context,
            )
            .unwrap_err();
        assert_eq!(
            open_handles.violation,
            OracleViolation::Storage(StorageViolation::AccountOpenHandles { handles: 2 })
        );

        let mut crash_events = base_phases();
        crash_events.push(crash(9));
        let crash_error = observe_all(crash_events).unwrap_err();
        assert_eq!(
            crash_error.violation,
            OracleViolation::Storage(StorageViolation::CrashChannelMismatch {
                expected: 10,
                actual: 9
            })
        );

        let mut missing_events = base_phases();
        missing_events.remove(0);
        missing_events.extend([
            crash(10),
            accounting,
            phase(
                StorageTracePhase::StorageFault,
                StorageTraceOutcome::NotRequested,
            ),
            phase(
                StorageTracePhase::Accounting,
                StorageTraceOutcome::Completed,
            ),
            phase(StorageTracePhase::Finalize, StorageTraceOutcome::Completed),
            StorageTraceEvent::Finalize {
                artifacts: 10,
                faults_recovered: 0,
                verified: true,
            },
        ]);
        let missing_error = observe_all(missing_events).unwrap_err();
        assert_eq!(
            missing_error.violation,
            OracleViolation::Storage(StorageViolation::MissingPhase {
                phase: StorageTracePhase::Prepare
            })
        );

        let mut isolation_events = base_phases();
        isolation_events.extend([
            crash(10),
            StorageTraceEvent::Fault {
                fault: StorageFault::NoSpace,
                injected: true,
                recovered: true,
                durable_after: true,
            },
            phase(
                StorageTracePhase::StorageFault,
                StorageTraceOutcome::Recovered,
            ),
            accounting,
            phase(
                StorageTracePhase::Accounting,
                StorageTraceOutcome::Completed,
            ),
            phase(StorageTracePhase::Finalize, StorageTraceOutcome::Completed),
            StorageTraceEvent::Finalize {
                artifacts: 10,
                faults_recovered: 1,
                verified: true,
            },
        ]);
        let isolation_error = observe_all(isolation_events).unwrap_err();
        assert_eq!(
            isolation_error.violation,
            OracleViolation::Storage(StorageViolation::FaultIsolation {
                faults: 1,
                recovered_channels: 0
            })
        );

        let mut finalize_events = base_phases();
        finalize_events.extend([
            crash(10),
            accounting,
            phase(
                StorageTracePhase::StorageFault,
                StorageTraceOutcome::NotRequested,
            ),
            phase(
                StorageTracePhase::Accounting,
                StorageTraceOutcome::Completed,
            ),
            phase(StorageTracePhase::Finalize, StorageTraceOutcome::Completed),
            StorageTraceEvent::Finalize {
                artifacts: 9,
                faults_recovered: 0,
                verified: true,
            },
        ]);
        let finalize_error = observe_all(finalize_events).unwrap_err();
        assert_eq!(
            finalize_error.violation,
            OracleViolation::Storage(StorageViolation::FinalizeChannelMismatch {
                expected: 10,
                actual: 9
            })
        );
    }

    #[test]
    fn replay_oracle_rejects_illegal_lifecycle_cadence_queue_and_finalization() {
        use super::ReplayOracle;
        use crate::trace::{
            ReplayLifecycleState, ReplayOutputFailureKind, ReplayOutputTraceEvent,
            ReplayOutputTraceKind, ReplayTraceEvent,
        };
        let metadata = metadata();
        let limits = RunLimits {
            max_steps: 100,
            max_virtual_time_ns: 1_000_000,
            max_pending_wakes: 10,
        };
        let trace_limits = TraceLimits {
            max_records: 100,
            max_bytes: 100_000,
        };
        let context = base_context(
            &metadata,
            &limits,
            &trace_limits,
            SimulationStatus::Completed,
        );
        let actor = ActorId::new(7);
        let at = |sequence: u64, time_ns: u64, event: ReplayTraceEvent| TraceRecord {
            sequence,
            time: SimTime::from_nanoseconds(time_ns),
            event: TraceEventKind::Replay { actor, event },
        };
        let mut oracle = ReplayOracle::new();
        oracle
            .observe(
                &at(
                    1,
                    0,
                    ReplayTraceEvent::Lifecycle {
                        state: ReplayLifecycleState::Created,
                    },
                ),
                &context,
            )
            .unwrap();
        let illegal = oracle
            .observe(
                &at(
                    2,
                    1,
                    ReplayTraceEvent::Lifecycle {
                        state: ReplayLifecycleState::Finalized,
                    },
                ),
                &context,
            )
            .unwrap_err();
        assert_eq!(
            illegal.violation,
            OracleViolation::Replay(super::ReplayViolation::IllegalLifecycle {
                actor,
                from: ReplayLifecycleState::Created,
                to: ReplayLifecycleState::Finalized,
            })
        );

        let mut cadence = ReplayOracle::new();
        for record in [
            at(
                1,
                0,
                ReplayTraceEvent::Lifecycle {
                    state: ReplayLifecycleState::Created,
                },
            ),
            at(
                2,
                1,
                ReplayTraceEvent::Lifecycle {
                    state: ReplayLifecycleState::Ready,
                },
            ),
            at(
                3,
                2,
                ReplayTraceEvent::Lifecycle {
                    state: ReplayLifecycleState::Playing,
                },
            ),
            at(
                4,
                10,
                ReplayTraceEvent::FrameEmitted {
                    sensor_clock_us: 10,
                    immediate: false,
                    frame_interval_ns: 100,
                    dropped_frames: 0,
                },
            ),
        ] {
            cadence.observe(&record, &context).unwrap();
        }
        let cadence_error = cadence
            .observe(
                &at(
                    5,
                    50,
                    ReplayTraceEvent::FrameEmitted {
                        sensor_clock_us: 50,
                        immediate: false,
                        frame_interval_ns: 100,
                        dropped_frames: 0,
                    },
                ),
                &context,
            )
            .unwrap_err();
        assert!(matches!(
            cadence_error.violation,
            OracleViolation::Replay(super::ReplayViolation::FrameCadence { .. })
        ));

        let mut queue = ReplayOracle::new();
        queue
            .observe(
                &at(
                    1,
                    0,
                    ReplayTraceEvent::Lifecycle {
                        state: ReplayLifecycleState::Created,
                    },
                ),
                &context,
            )
            .unwrap();
        queue
            .observe(
                &at(
                    2,
                    1,
                    ReplayTraceEvent::Limits {
                        control_count_limit: 1,
                        control_byte_limit: 64,
                        frame_interval_ns: 100,
                    },
                ),
                &context,
            )
            .unwrap();
        queue
            .observe(
                &at(
                    3,
                    2,
                    ReplayTraceEvent::Output {
                        event: ReplayOutputTraceEvent::Enqueued {
                            kind: ReplayOutputTraceKind::Control,
                            bytes: 4,
                            control_count: 1,
                            control_bytes: 4,
                            frame_pending: false,
                            piezo_pending: false,
                            lvdt_pending: false,
                            dropped_frames: 0,
                        },
                    },
                ),
                &context,
            )
            .unwrap();
        let queue_error = queue
            .observe(
                &at(
                    4,
                    3,
                    ReplayTraceEvent::Output {
                        event: ReplayOutputTraceEvent::Enqueued {
                            kind: ReplayOutputTraceKind::Control,
                            bytes: 4,
                            control_count: 2,
                            control_bytes: 8,
                            frame_pending: false,
                            piezo_pending: false,
                            lvdt_pending: false,
                            dropped_frames: 0,
                        },
                    },
                ),
                &context,
            )
            .unwrap_err();
        assert_eq!(
            queue_error.violation,
            OracleViolation::Replay(super::ReplayViolation::QueueCountLimit {
                actor,
                count: 2,
                limit: 1,
            })
        );

        let mut finalization = ReplayOracle::new();
        for record in [
            at(
                1,
                0,
                ReplayTraceEvent::Lifecycle {
                    state: ReplayLifecycleState::Created,
                },
            ),
            at(
                2,
                1,
                ReplayTraceEvent::Lifecycle {
                    state: ReplayLifecycleState::Finalizing,
                },
            ),
            at(
                3,
                2,
                ReplayTraceEvent::Output {
                    event: ReplayOutputTraceEvent::Failed {
                        failure: ReplayOutputFailureKind::BrokenPipe,
                    },
                },
            ),
            at(
                4,
                3,
                ReplayTraceEvent::Output {
                    event: ReplayOutputTraceEvent::Closed {
                        control_count: 0,
                        control_bytes: 0,
                        frame_pending: false,
                        piezo_pending: false,
                        lvdt_pending: false,
                        failed: true,
                    },
                },
            ),
        ] {
            finalization.observe(&record, &context).unwrap();
        }
        let finalization_error = finalization
            .observe(
                &at(
                    5,
                    4,
                    ReplayTraceEvent::Finalized {
                        total_events: 0,
                        total_triggers: 0,
                        outcome: crate::trace::ReplayFinalizationOutcome::Clean,
                    },
                ),
                &context,
            )
            .unwrap_err();
        assert_eq!(
            finalization_error.violation,
            OracleViolation::Replay(super::ReplayViolation::FinalizationOutputFailed { actor })
        );
    }
}
