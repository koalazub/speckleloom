use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::clock::SimTime;
use crate::kernel::{ActorId, KernelCounters};
use crate::plan::{RunLimits, TraceLimits};
use crate::trace::{TraceEventKind, TraceMetadata, TraceRecord, TraceStats};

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
}

impl OracleId {
    pub const ALL: &'static [OracleId] = &[
        Self::Protocol,
        Self::Liveness,
        Self::Accounting,
        Self::Bounds,
    ];

    pub const fn code(self) -> u32 {
        match self {
            Self::Protocol => 1,
            Self::Liveness => 2,
            Self::Accounting => 3,
            Self::Bounds => 4,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Protocol => "protocol",
            Self::Liveness => "liveness",
            Self::Accounting => "accounting",
            Self::Bounds => "bounds",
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OracleViolation {
    Protocol(ProtocolViolation),
    Liveness(LivenessViolation),
    Accounting(AccountingViolation),
    Bounds(BoundsViolation),
}

impl OracleViolation {
    pub const fn family(self) -> &'static str {
        match self {
            Self::Protocol(_) => "protocol",
            Self::Liveness(_) => "liveness",
            Self::Accounting(_) => "accounting",
            Self::Bounds(_) => "bounds",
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
}

impl OracleRegistry {
    pub fn new() -> Self {
        Self {
            oracles: BTreeMap::new(),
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
        for oracle in self.oracles.values_mut() {
            oracle.observe(record, context)?;
        }
        Ok(())
    }

    pub fn finish(&mut self, context: &OracleContext<'_>) -> Result<(), OracleFailure> {
        for oracle in self.oracles.values_mut() {
            oracle.finish(context)?;
        }
        Ok(())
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
}

impl ProtocolOracle {
    fn new() -> Self {
        Self {
            issued: BTreeSet::new(),
            outstanding: BTreeMap::new(),
            accepted: BTreeSet::new(),
            server_accepted: BTreeSet::new(),
            last_issued: None,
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
            | TraceEventKind::OracleFailed { .. } => {}
        }
        Ok(())
    }

    fn finish(&mut self, _context: &OracleContext<'_>) -> Result<(), OracleFailure> {
        Ok(())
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
}

impl LivenessOracle {
    fn new() -> Self {
        Self {
            outstanding: BTreeSet::new(),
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
                self.outstanding.insert(sequence);
            }
            TraceEventKind::ResponseAccepted { sequence, .. } => {
                self.outstanding.remove(&sequence);
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(&mut self, context: &OracleContext<'_>) -> Result<(), OracleFailure> {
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
                self.sent = self.sent.saturating_add(1);
                self.sent_bytes = self.sent_bytes.saturating_add(payload_bytes);
            }
            TraceEventKind::MessageDuplicated { payload_bytes, .. } => {
                self.duplicated = self.duplicated.saturating_add(1);
                self.duplicated_bytes = self.duplicated_bytes.saturating_add(payload_bytes);
            }
            TraceEventKind::MessageDelivered { payload_bytes, .. } => {
                self.delivered = self.delivered.saturating_add(1);
                self.delivered_bytes = self.delivered_bytes.saturating_add(payload_bytes);
            }
            TraceEventKind::MessageDropped { payload_bytes, .. } => {
                self.dropped = self.dropped.saturating_add(1);
                self.dropped_bytes = self.dropped_bytes.saturating_add(payload_bytes);
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(&mut self, context: &OracleContext<'_>) -> Result<(), OracleFailure> {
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
struct BoundsOracle;

impl BoundsOracle {
    fn new() -> Self {
        Self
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
        if context.steps > context.limits.max_steps {
            return Err(bounds_failure(
                BoundsViolation::Steps {
                    steps: context.steps,
                    limit: context.limits.max_steps,
                },
                context,
            ));
        }
        if context.now.nanoseconds() > context.limits.max_virtual_time_ns {
            return Err(bounds_failure(
                BoundsViolation::VirtualTime {
                    time_ns: context.now.nanoseconds(),
                    limit_ns: context.limits.max_virtual_time_ns,
                },
                context,
            ));
        }
        if context.kernel.peak_pending > context.limits.max_pending_wakes {
            return Err(bounds_failure(
                BoundsViolation::PendingWakes {
                    peak: context.kernel.peak_pending,
                    limit: context.limits.max_pending_wakes,
                },
                context,
            ));
        }
        if context.trace.stored_records > context.trace_limits.max_records {
            return Err(bounds_failure(
                BoundsViolation::TraceRecords {
                    stored: context.trace.stored_records,
                    limit: context.trace_limits.max_records,
                },
                context,
            ));
        }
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
                OracleId::Bounds
            ]
        );
        assert_eq!(OracleId::Protocol.code(), 1);
        assert_eq!(OracleId::Bounds.code(), 4);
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
}
