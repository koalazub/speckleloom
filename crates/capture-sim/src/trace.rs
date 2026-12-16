use std::fmt;

use crate::clock::SimTime;
use crate::digest::{ConfigHash, TraceHash, sha256};
use crate::kernel::{ActorId, MessageId, WakeId, WakeReason};
use crate::oracles::{OracleId, OracleViolation};
use crate::plan::{FaultSpec, MAX_TRACE_BYTES, MAX_TRACE_RECORDS, ScenarioId, TraceLimits};
use crate::rng::SimSeed;

pub const TRACE_SCHEMA_VERSION: u32 = 1;
pub const PROTOCOL_SCHEMA_VERSION: u32 = 1;
pub const BUILD_REVISION: &str = concat!("capture-sim/", env!("CARGO_PKG_VERSION"));

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TraceError {
    InvalidBuildRevision,
    InvalidRecordLimit { value: u64, maximum: u64 },
    InvalidByteLimit { value: u64, maximum: u64 },
    ByteBudgetTooSmall { minimum: u64, actual: u64 },
}

impl fmt::Display for TraceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBuildRevision => write!(formatter, "build revision is invalid"),
            Self::InvalidRecordLimit { value, maximum } => {
                write!(
                    formatter,
                    "trace record limit {value} is outside 1..={maximum}"
                )
            }
            Self::InvalidByteLimit { value, maximum } => {
                write!(
                    formatter,
                    "trace byte limit {value} is outside 1..={maximum}"
                )
            }
            Self::ByteBudgetTooSmall { minimum, actual } => {
                write!(
                    formatter,
                    "trace byte limit {actual} is below minimum {minimum}"
                )
            }
        }
    }
}

impl std::error::Error for TraceError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildRevision(String);

fn valid_revision_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'/' | b'+' | b'@')
}

impl BuildRevision {
    pub fn new(value: &str) -> Result<Self, TraceError> {
        if value.is_empty() || value.len() > 64 || !value.bytes().all(valid_revision_byte) {
            return Err(TraceError::InvalidBuildRevision);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn current() -> Self {
        Self(BUILD_REVISION.to_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceMetadata {
    pub trace_schema_version: u32,
    pub protocol_schema_version: u32,
    pub scenario: ScenarioId,
    pub seed: SimSeed,
    pub config_hash: ConfigHash,
    pub build_revision: BuildRevision,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestRejection {
    UnexpectedSequence,
    GenerationMismatch,
}

impl RequestRejection {
    pub const fn name(self) -> &'static str {
        match self {
            Self::UnexpectedSequence => "unexpected_sequence",
            Self::GenerationMismatch => "generation_mismatch",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponseRejection {
    UnknownSequence,
    DuplicateResponse,
}

impl ResponseRejection {
    pub const fn name(self) -> &'static str {
        match self {
            Self::UnknownSequence => "unknown_sequence",
            Self::DuplicateResponse => "duplicate_response",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceEventKind {
    WakeScheduled {
        wake_id: WakeId,
        actor: ActorId,
        deadline: SimTime,
        reason: WakeReason,
    },
    WakeCanceled {
        wake_id: WakeId,
        actor: ActorId,
        deadline: SimTime,
        reason: WakeReason,
    },
    WakeFired {
        wake_id: WakeId,
        actor: ActorId,
        deadline: SimTime,
        reason: WakeReason,
    },
    FaultInjected {
        index: u32,
        fault: FaultSpec,
    },
    MessageSent {
        message_id: MessageId,
        from: ActorId,
        to: ActorId,
        sequence: u64,
        generation: u64,
        payload_bytes: u64,
    },
    MessageDelivered {
        message_id: MessageId,
        from: ActorId,
        to: ActorId,
        sequence: u64,
        generation: u64,
        payload_bytes: u64,
    },
    MessageDropped {
        message_id: MessageId,
        from: ActorId,
        to: ActorId,
        sequence: u64,
        payload_bytes: u64,
    },
    MessageDuplicated {
        original_id: MessageId,
        duplicate_id: MessageId,
        from: ActorId,
        to: ActorId,
        sequence: u64,
        payload_bytes: u64,
    },
    MessageCorrupted {
        message_id: MessageId,
        original_sequence: u64,
        corrupted_sequence: u64,
    },
    RequestIssued {
        actor: ActorId,
        sequence: u64,
        payload_bytes: u64,
    },
    RequestRetried {
        actor: ActorId,
        sequence: u64,
        attempt: u32,
    },
    RequestAccepted {
        actor: ActorId,
        sequence: u64,
        payload_bytes: u64,
    },
    RequestRejected {
        actor: ActorId,
        sequence: u64,
        rejection: RequestRejection,
    },
    ResponseAccepted {
        actor: ActorId,
        sequence: u64,
        payload_bytes: u64,
    },
    ResponseRejected {
        actor: ActorId,
        sequence: u64,
        rejection: ResponseRejection,
    },
    OracleFailed {
        oracle: OracleId,
        violation: OracleViolation,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TraceRecord {
    pub sequence: u64,
    pub time: SimTime,
    pub event: TraceEventKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceStatus {
    Passed,
    Failed,
}

impl TraceStatus {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TraceFooter {
    pub steps: u64,
    pub final_time: SimTime,
    pub status: TraceStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct TraceStats {
    pub total_records: u64,
    pub stored_records: u64,
    pub dropped_records: u64,
    pub stored_bytes: u64,
    pub dropped_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceArtifact {
    pub bytes: Vec<u8>,
    pub hash: TraceHash,
    pub stats: TraceStats,
}

fn push_u64(output: &mut Vec<u8>, value: u64) {
    let mut buffer = [0u8; 20];
    let mut index = buffer.len();
    let mut remaining = value;
    loop {
        index -= 1;
        buffer[index] = b'0' + (remaining % 10) as u8;
        remaining /= 10;
        if remaining == 0 {
            break;
        }
    }
    output.extend_from_slice(&buffer[index..]);
}

fn push_key_u64(output: &mut Vec<u8>, key: &str, value: u64) {
    output.push(b' ');
    output.extend_from_slice(key.as_bytes());
    output.push(b'=');
    push_u64(output, value);
}

fn push_key_token(output: &mut Vec<u8>, key: &str, token: &str) {
    output.push(b' ');
    output.extend_from_slice(key.as_bytes());
    output.push(b'=');
    output.extend_from_slice(token.as_bytes());
}

fn encode_header(metadata: &TraceMetadata, output: &mut Vec<u8>) {
    output.extend_from_slice(b"capture-sim-trace ");
    push_u64(output, metadata.trace_schema_version as u64);
    output.push(b'\n');
    output.extend_from_slice(b"meta");
    push_key_u64(output, "trace_schema", metadata.trace_schema_version as u64);
    push_key_u64(
        output,
        "protocol_schema",
        metadata.protocol_schema_version as u64,
    );
    push_key_token(output, "scenario", metadata.scenario.name());
    push_key_u64(output, "seed", metadata.seed.value());
    let config_hex = metadata.config_hash.to_hex();
    push_key_token(output, "config_sha256", &config_hex);
    push_key_token(output, "build", metadata.build_revision.as_str());
    output.push(b'\n');
}

fn encode_fault(output: &mut Vec<u8>, fault: FaultSpec) {
    output.extend_from_slice(b"fault_injected");
    match fault {
        FaultSpec::DelayWake {
            actor,
            ordinal,
            delay_ns,
        } => {
            output.extend_from_slice(b" kind=delay_wake");
            push_key_u64(output, "actor", actor.raw() as u64);
            push_key_u64(output, "ordinal", ordinal as u64);
            push_key_u64(output, "delay_ns", delay_ns);
        }
        FaultSpec::StallWake { actor, ordinal } => {
            output.extend_from_slice(b" kind=stall_wake");
            push_key_u64(output, "actor", actor.raw() as u64);
            push_key_u64(output, "ordinal", ordinal as u64);
        }
        FaultSpec::DropMessage { ordinal } => {
            output.extend_from_slice(b" kind=drop_message");
            push_key_u64(output, "ordinal", ordinal as u64);
        }
        FaultSpec::DuplicateMessage { ordinal } => {
            output.extend_from_slice(b" kind=duplicate_message");
            push_key_u64(output, "ordinal", ordinal as u64);
        }
        FaultSpec::CorruptSequence { ordinal, delta } => {
            output.extend_from_slice(b" kind=corrupt_sequence");
            push_key_u64(output, "ordinal", ordinal as u64);
            push_key_u64(output, "delta", delta as u64);
        }
    }
}

fn encode_event(event: TraceEventKind, output: &mut Vec<u8>) {
    match event {
        TraceEventKind::WakeScheduled {
            wake_id,
            actor,
            deadline,
            reason,
        } => {
            output.extend_from_slice(b"wake_scheduled");
            push_key_u64(output, "id", wake_id.raw());
            push_key_u64(output, "actor", actor.raw() as u64);
            push_key_u64(output, "deadline_ns", deadline.nanoseconds());
            push_key_token(output, "reason", reason.name());
        }
        TraceEventKind::WakeCanceled {
            wake_id,
            actor,
            deadline,
            reason,
        } => {
            output.extend_from_slice(b"wake_canceled");
            push_key_u64(output, "id", wake_id.raw());
            push_key_u64(output, "actor", actor.raw() as u64);
            push_key_u64(output, "deadline_ns", deadline.nanoseconds());
            push_key_token(output, "reason", reason.name());
        }
        TraceEventKind::WakeFired {
            wake_id,
            actor,
            deadline,
            reason,
        } => {
            output.extend_from_slice(b"wake_fired");
            push_key_u64(output, "id", wake_id.raw());
            push_key_u64(output, "actor", actor.raw() as u64);
            push_key_u64(output, "deadline_ns", deadline.nanoseconds());
            push_key_token(output, "reason", reason.name());
        }
        TraceEventKind::FaultInjected { index, fault } => {
            encode_fault(output, fault);
            push_key_u64(output, "index", index as u64);
        }
        TraceEventKind::MessageSent {
            message_id,
            from,
            to,
            sequence,
            generation,
            payload_bytes,
        } => {
            output.extend_from_slice(b"message_sent");
            push_key_u64(output, "id", message_id.raw());
            push_key_u64(output, "from", from.raw() as u64);
            push_key_u64(output, "to", to.raw() as u64);
            push_key_u64(output, "sequence", sequence);
            push_key_u64(output, "generation", generation);
            push_key_u64(output, "bytes", payload_bytes);
        }
        TraceEventKind::MessageDelivered {
            message_id,
            from,
            to,
            sequence,
            generation,
            payload_bytes,
        } => {
            output.extend_from_slice(b"message_delivered");
            push_key_u64(output, "id", message_id.raw());
            push_key_u64(output, "from", from.raw() as u64);
            push_key_u64(output, "to", to.raw() as u64);
            push_key_u64(output, "sequence", sequence);
            push_key_u64(output, "generation", generation);
            push_key_u64(output, "bytes", payload_bytes);
        }
        TraceEventKind::MessageDropped {
            message_id,
            from,
            to,
            sequence,
            payload_bytes,
        } => {
            output.extend_from_slice(b"message_dropped");
            push_key_u64(output, "id", message_id.raw());
            push_key_u64(output, "from", from.raw() as u64);
            push_key_u64(output, "to", to.raw() as u64);
            push_key_u64(output, "sequence", sequence);
            push_key_u64(output, "bytes", payload_bytes);
        }
        TraceEventKind::MessageDuplicated {
            original_id,
            duplicate_id,
            from,
            to,
            sequence,
            payload_bytes,
        } => {
            output.extend_from_slice(b"message_duplicated");
            push_key_u64(output, "original_id", original_id.raw());
            push_key_u64(output, "duplicate_id", duplicate_id.raw());
            push_key_u64(output, "from", from.raw() as u64);
            push_key_u64(output, "to", to.raw() as u64);
            push_key_u64(output, "sequence", sequence);
            push_key_u64(output, "bytes", payload_bytes);
        }
        TraceEventKind::MessageCorrupted {
            message_id,
            original_sequence,
            corrupted_sequence,
        } => {
            output.extend_from_slice(b"message_corrupted");
            push_key_u64(output, "id", message_id.raw());
            push_key_u64(output, "original_sequence", original_sequence);
            push_key_u64(output, "corrupted_sequence", corrupted_sequence);
        }
        TraceEventKind::RequestIssued {
            actor,
            sequence,
            payload_bytes,
        } => {
            output.extend_from_slice(b"request_issued");
            push_key_u64(output, "actor", actor.raw() as u64);
            push_key_u64(output, "sequence", sequence);
            push_key_u64(output, "bytes", payload_bytes);
        }
        TraceEventKind::RequestRetried {
            actor,
            sequence,
            attempt,
        } => {
            output.extend_from_slice(b"request_retried");
            push_key_u64(output, "actor", actor.raw() as u64);
            push_key_u64(output, "sequence", sequence);
            push_key_u64(output, "attempt", attempt as u64);
        }
        TraceEventKind::RequestAccepted {
            actor,
            sequence,
            payload_bytes,
        } => {
            output.extend_from_slice(b"request_accepted");
            push_key_u64(output, "actor", actor.raw() as u64);
            push_key_u64(output, "sequence", sequence);
            push_key_u64(output, "bytes", payload_bytes);
        }
        TraceEventKind::RequestRejected {
            actor,
            sequence,
            rejection,
        } => {
            output.extend_from_slice(b"request_rejected");
            push_key_u64(output, "actor", actor.raw() as u64);
            push_key_u64(output, "sequence", sequence);
            push_key_token(output, "reason", rejection.name());
        }
        TraceEventKind::ResponseAccepted {
            actor,
            sequence,
            payload_bytes,
        } => {
            output.extend_from_slice(b"response_accepted");
            push_key_u64(output, "actor", actor.raw() as u64);
            push_key_u64(output, "sequence", sequence);
            push_key_u64(output, "bytes", payload_bytes);
        }
        TraceEventKind::ResponseRejected {
            actor,
            sequence,
            rejection,
        } => {
            output.extend_from_slice(b"response_rejected");
            push_key_u64(output, "actor", actor.raw() as u64);
            push_key_u64(output, "sequence", sequence);
            push_key_token(output, "reason", rejection.name());
        }
        TraceEventKind::OracleFailed { oracle, violation } => {
            output.extend_from_slice(b"oracle_failed");
            push_key_token(output, "oracle", oracle.name());
            let code = violation.canonical_kind();
            push_key_token(output, "violation", code);
        }
    }
}

fn encode_record_line(record: &TraceRecord, output: &mut Vec<u8>) {
    output.extend_from_slice(b"r ");
    push_u64(output, record.sequence);
    output.push(b' ');
    push_u64(output, record.time.nanoseconds());
    output.push(b' ');
    encode_event(record.event, output);
    output.push(b'\n');
}

fn encode_footer(footer: &TraceFooter, stats: &TraceStats, output: &mut Vec<u8>) {
    output.extend_from_slice(b"end");
    push_key_u64(output, "records_total", stats.total_records);
    push_key_u64(output, "records_stored", stats.stored_records);
    push_key_u64(output, "dropped_records", stats.dropped_records);
    push_key_u64(output, "dropped_bytes", stats.dropped_bytes);
    push_key_u64(output, "steps", footer.steps);
    push_key_u64(output, "time_ns", footer.final_time.nanoseconds());
    push_key_token(output, "status", footer.status.name());
    output.push(b'\n');
}

fn maximum_footer_bytes() -> usize {
    let footer = TraceFooter {
        steps: u64::MAX,
        final_time: SimTime::MAX,
        status: TraceStatus::Failed,
    };
    let stats = TraceStats {
        total_records: u64::MAX,
        stored_records: u64::MAX,
        dropped_records: u64::MAX,
        stored_bytes: u64::MAX,
        dropped_bytes: u64::MAX,
    };
    let mut bytes = Vec::new();
    encode_footer(&footer, &stats, &mut bytes);
    bytes.len()
}

#[derive(Debug)]
pub struct TraceBuffer {
    metadata: TraceMetadata,
    limits: TraceLimits,
    records: Vec<TraceRecord>,
    total_records: u64,
    stored_bytes: u64,
    dropped_records: u64,
    dropped_bytes: u64,
    record_budget: u64,
    scratch: Vec<u8>,
}

impl TraceBuffer {
    pub fn new(metadata: TraceMetadata, limits: TraceLimits) -> Result<Self, TraceError> {
        if limits.max_records == 0 || limits.max_records > MAX_TRACE_RECORDS {
            return Err(TraceError::InvalidRecordLimit {
                value: limits.max_records,
                maximum: MAX_TRACE_RECORDS,
            });
        }
        if limits.max_bytes == 0 || limits.max_bytes > MAX_TRACE_BYTES {
            return Err(TraceError::InvalidByteLimit {
                value: limits.max_bytes,
                maximum: MAX_TRACE_BYTES,
            });
        }
        let mut header = Vec::new();
        encode_header(&metadata, &mut header);
        let header_bytes = header.len() as u64;
        let footer_bytes = maximum_footer_bytes() as u64;
        let minimum = header_bytes.saturating_add(footer_bytes);
        if limits.max_bytes < minimum {
            return Err(TraceError::ByteBudgetTooSmall {
                minimum,
                actual: limits.max_bytes,
            });
        }
        let record_budget = limits.max_bytes - minimum;
        Ok(Self {
            metadata,
            limits,
            records: Vec::with_capacity(limits.max_records as usize),
            total_records: 0,
            stored_bytes: 0,
            dropped_records: 0,
            dropped_bytes: 0,
            record_budget,
            scratch: Vec::new(),
        })
    }

    pub fn metadata(&self) -> &TraceMetadata {
        &self.metadata
    }

    pub fn append(&mut self, time: SimTime, event: TraceEventKind) -> TraceRecord {
        let sequence = self.total_records.saturating_add(1);
        self.total_records = sequence;
        let record = TraceRecord {
            sequence,
            time,
            event,
        };
        self.scratch.clear();
        encode_record_line(&record, &mut self.scratch);
        let line_bytes = self.scratch.len() as u64;
        if self.records.len() < self.limits.max_records as usize
            && self.stored_bytes.saturating_add(line_bytes) <= self.record_budget
        {
            self.records.push(record);
            self.stored_bytes = self.stored_bytes.saturating_add(line_bytes);
        } else {
            self.dropped_records = self.dropped_records.saturating_add(1);
            self.dropped_bytes = self.dropped_bytes.saturating_add(line_bytes);
        }
        record
    }

    pub fn stats(&self) -> TraceStats {
        TraceStats {
            total_records: self.total_records,
            stored_records: self.records.len() as u64,
            dropped_records: self.dropped_records,
            stored_bytes: self.stored_bytes,
            dropped_bytes: self.dropped_bytes,
        }
    }

    pub fn finalize(self, footer: TraceFooter) -> TraceArtifact {
        let stats = self.stats();
        let mut bytes = Vec::with_capacity(self.limits.max_bytes as usize);
        encode_header(&self.metadata, &mut bytes);
        for record in &self.records {
            encode_record_line(record, &mut bytes);
        }
        encode_footer(&footer, &stats, &mut bytes);
        let hash = TraceHash::from_bytes(sha256(&bytes));
        TraceArtifact { bytes, hash, stats }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BuildRevision, PROTOCOL_SCHEMA_VERSION, TRACE_SCHEMA_VERSION, TraceBuffer, TraceError,
        TraceEventKind, TraceFooter, TraceMetadata, TraceStatus,
    };
    use crate::clock::SimTime;
    use crate::digest::{ConfigHash, TraceHash, sha256};
    use crate::kernel::{ActorId, MessageId};
    use crate::plan::{ScenarioId, TraceLimits};
    use crate::rng::SimSeed;

    fn metadata() -> TraceMetadata {
        TraceMetadata {
            trace_schema_version: TRACE_SCHEMA_VERSION,
            protocol_schema_version: PROTOCOL_SCHEMA_VERSION,
            scenario: ScenarioId::ProtocolPipeline,
            seed: SimSeed::new(42),
            config_hash: ConfigHash::from_bytes(sha256(b"plan")),
            build_revision: BuildRevision::new("test/build-1").unwrap(),
        }
    }

    fn message_event(message_id: u64) -> TraceEventKind {
        TraceEventKind::MessageSent {
            message_id: MessageId::new(message_id),
            from: ActorId::new(1),
            to: ActorId::new(2),
            sequence: message_id,
            generation: 1,
            payload_bytes: 16,
        }
    }

    #[test]
    fn canonical_serialization_matches_pinned_bytes_and_hash() {
        let metadata = metadata();
        let mut buffer = TraceBuffer::new(
            metadata.clone(),
            TraceLimits {
                max_records: 8,
                max_bytes: 4096,
            },
        )
        .unwrap();
        let event = TraceEventKind::WakeScheduled {
            wake_id: {
                let mut kernel = crate::kernel::SimKernel::<u8>::new(
                    crate::clock::SimClock::new(SimTime::ZERO),
                    1,
                )
                .unwrap();
                kernel
                    .schedule(
                        ActorId::new(3),
                        crate::clock::WakeAt::new(SimTime::from_nanoseconds(120)),
                        0,
                    )
                    .unwrap()
            },
            actor: ActorId::new(3),
            deadline: SimTime::from_nanoseconds(120),
            reason: crate::kernel::WakeReason::ClientSend,
        };
        let record = buffer.append(SimTime::from_nanoseconds(10), event);
        assert_eq!(record.sequence, 1);
        let artifact = buffer.finalize(TraceFooter {
            steps: 1,
            final_time: SimTime::from_nanoseconds(120),
            status: TraceStatus::Passed,
        });
        let config_hex = metadata.config_hash.to_hex();
        let expected = format!(
            "capture-sim-trace 1\nmeta trace_schema=1 protocol_schema=1 scenario=protocol_pipeline seed=42 config_sha256={config_hex} build=test/build-1\nr 1 10 wake_scheduled id=1 actor=3 deadline_ns=120 reason=client_send\nend records_total=1 records_stored=1 dropped_records=0 dropped_bytes=0 steps=1 time_ns=120 status=passed\n"
        );
        assert_eq!(String::from_utf8(artifact.bytes.clone()).unwrap(), expected);
        assert_eq!(
            artifact.hash,
            TraceHash::from_bytes(sha256(artifact.bytes.as_slice()))
        );
        let mut second = TraceBuffer::new(
            metadata,
            TraceLimits {
                max_records: 8,
                max_bytes: 4096,
            },
        )
        .unwrap();
        second.append(SimTime::from_nanoseconds(10), event);
        let second_artifact = second.finalize(TraceFooter {
            steps: 1,
            final_time: SimTime::from_nanoseconds(120),
            status: TraceStatus::Passed,
        });
        assert_eq!(artifact.bytes, second_artifact.bytes);
        assert_eq!(artifact.hash, second_artifact.hash);
    }

    #[test]
    fn record_limit_truncates_with_accounting() {
        let metadata = metadata();
        let limits = TraceLimits {
            max_records: 2,
            max_bytes: 4096,
        };
        let mut first = TraceBuffer::new(metadata.clone(), limits).unwrap();
        let mut second = TraceBuffer::new(metadata, limits).unwrap();
        for index in 1..=5 {
            first.append(SimTime::from_nanoseconds(index), message_event(index));
            second.append(SimTime::from_nanoseconds(index), message_event(index));
        }
        let stats = first.stats();
        assert_eq!(stats.total_records, 5);
        assert_eq!(stats.stored_records, 2);
        assert_eq!(stats.dropped_records, 3);
        assert!(stats.stored_bytes > 0);
        assert!(stats.dropped_bytes > 0);
        let first_artifact = first.finalize(TraceFooter {
            steps: 5,
            final_time: SimTime::from_nanoseconds(5),
            status: TraceStatus::Passed,
        });
        let second_artifact = second.finalize(TraceFooter {
            steps: 5,
            final_time: SimTime::from_nanoseconds(5),
            status: TraceStatus::Passed,
        });
        assert_eq!(first_artifact.bytes, second_artifact.bytes);
        assert_eq!(first_artifact.hash, second_artifact.hash);
        let text = String::from_utf8(first_artifact.bytes).unwrap();
        assert!(text.contains("dropped_records=3"));
        assert!(text.contains("records_stored=2"));
        assert!(!text.contains("sequence=5"));
    }

    #[test]
    fn byte_limit_bounds_serialized_trace() {
        let metadata = metadata();
        let limits = TraceLimits {
            max_records: 1000,
            max_bytes: 1024,
        };
        let mut buffer = TraceBuffer::new(metadata, limits).unwrap();
        for index in 1..=100 {
            buffer.append(SimTime::from_nanoseconds(index), message_event(index));
        }
        let stats = buffer.stats();
        assert!(stats.dropped_records > 0);
        assert!(stats.stored_records < 100);
        assert_eq!(stats.total_records, 100);
        assert_eq!(
            stats.stored_records + stats.dropped_records,
            stats.total_records
        );
        let artifact = buffer.finalize(TraceFooter {
            steps: 100,
            final_time: SimTime::from_nanoseconds(100),
            status: TraceStatus::Failed,
        });
        assert!(artifact.bytes.len() <= 1024);
        assert!(stats.stored_bytes <= 1024);
        assert_eq!(
            artifact.hash,
            TraceHash::from_bytes(sha256(artifact.bytes.as_slice()))
        );
    }

    #[test]
    fn invalid_limits_and_build_revision_are_rejected() {
        let metadata = metadata();
        assert!(matches!(
            TraceBuffer::new(
                metadata.clone(),
                TraceLimits {
                    max_records: 0,
                    max_bytes: 4096,
                }
            ),
            Err(TraceError::InvalidRecordLimit { .. })
        ));
        assert!(matches!(
            TraceBuffer::new(
                metadata.clone(),
                TraceLimits {
                    max_records: 8,
                    max_bytes: 64,
                }
            ),
            Err(TraceError::ByteBudgetTooSmall { .. })
        ));
        assert_eq!(
            BuildRevision::new(""),
            Err(TraceError::InvalidBuildRevision)
        );
        assert_eq!(
            BuildRevision::new("invalid revision"),
            Err(TraceError::InvalidBuildRevision)
        );
        assert!(BuildRevision::new("ok/build-1").is_ok());
        let hash = TraceHash::from_bytes([0xab; 32]);
        assert_eq!(TraceHash::from_hex(&hash.to_hex()).unwrap(), hash);
        assert!(matches!(
            TraceHash::from_hex("00"),
            Err(crate::digest::HashError::InvalidLength { .. })
        ));
        assert!(matches!(
            TraceHash::from_hex(&"z".repeat(64)),
            Err(crate::digest::HashError::InvalidDigit { .. })
        ));
    }
}
