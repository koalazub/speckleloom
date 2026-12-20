use std::collections::VecDeque;

use capture_protocol_core::{CommandKind, CommonMessage, Source};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use supervisor_core::{
    BeginCleanupReply, BrokerCompletion, BrokerDiagnostic, BrokerExit, BrokerFrameReader,
    BrokerOwner, BrokerOwnerEffect, BrokerOwnerError, BrokerOwnerEvent, BrokerReply, BrokerRequest,
    CleanupEffect, CleanupEvent, CleanupOwner, CleanupPhase, CleanupPolicy, CleanupStage,
    ControlPipeCore, ControlWriteFault, ExitStatus, FrameDecoder, PRODUCTION_BROKER_POLICY, Pid,
    ProcessEvent, ProcessExit, ProcessPhase, ProcessTable, Signal, StartViewerReply,
    StopViewerReply, SupervisorWake, ViewerStatusReply, ViewerToken, WakeSet, WriteProgress,
};

use crate::clock::{SimClock, SimTime, WakeAt};
use crate::digest::encode_hex;
use crate::kernel::{ActorId, KernelError, SimKernel, WakeId};
use crate::rng::{DetRng, RngDomain, RngStream, SimSeed};

const SUPERVISOR: ActorId = ActorId::new(1);
const WORKER: ActorId = ActorId::new(2);
const CLEANUP: ActorId = ActorId::new(3);
const MAX_STEPS: u32 = 2000;
const TRACE_LIMIT: usize = 2048;
const STDOUT_CAPACITY: usize = 1024;
const STDERR_LIMIT: usize = 4096;
const CONTROL_TIMEOUT_NS: u64 = 50;
const WORKER_STEP_NS: u64 = 2;
const WORKER_CRASH_DELAY_NS: u64 = 1;
const DEFAULT_GRACEFUL_NS: u64 = 1000;
const DEFAULT_INTERRUPT_NS: u64 = 500;
const DEFAULT_KILL_NS: u64 = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisorFault {
    Baseline,
    ChildCrash,
    ChildHang,
    ChildSignal,
    GrandchildLeak,
    BrokenPipe,
    StalledControl,
    TruncatedFrame,
    OversizedFrame,
    MalformedFrame,
    StaleReply,
    CleanupEscalation,
    PoisonedLock,
    SlowConsumer,
    CleanupBrokerGraceful,
    CleanupBrokerForced,
    CleanupBrokerWatchdog,
    CleanupBrokerControlStall,
    CleanupBrokerRepeatedDeadline,
}

impl SupervisorFault {
    pub const ALL: [Self; 19] = [
        Self::Baseline,
        Self::ChildCrash,
        Self::ChildHang,
        Self::ChildSignal,
        Self::GrandchildLeak,
        Self::BrokenPipe,
        Self::StalledControl,
        Self::TruncatedFrame,
        Self::OversizedFrame,
        Self::MalformedFrame,
        Self::StaleReply,
        Self::CleanupEscalation,
        Self::PoisonedLock,
        Self::SlowConsumer,
        Self::CleanupBrokerGraceful,
        Self::CleanupBrokerForced,
        Self::CleanupBrokerWatchdog,
        Self::CleanupBrokerControlStall,
        Self::CleanupBrokerRepeatedDeadline,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::ChildCrash => "child_crash",
            Self::ChildHang => "child_hang",
            Self::ChildSignal => "child_signal",
            Self::GrandchildLeak => "grandchild_leak",
            Self::BrokenPipe => "broken_pipe",
            Self::StalledControl => "stalled_control",
            Self::TruncatedFrame => "truncated_frame",
            Self::OversizedFrame => "oversized_frame",
            Self::MalformedFrame => "malformed_frame",
            Self::StaleReply => "stale_reply",
            Self::CleanupEscalation => "cleanup_escalation",
            Self::PoisonedLock => "poisoned_lock",
            Self::SlowConsumer => "slow_consumer",
            Self::CleanupBrokerGraceful => "cleanup_broker_graceful",
            Self::CleanupBrokerForced => "cleanup_broker_forced",
            Self::CleanupBrokerWatchdog => "cleanup_broker_watchdog",
            Self::CleanupBrokerControlStall => "cleanup_broker_control_stall",
            Self::CleanupBrokerRepeatedDeadline => "cleanup_broker_repeated_deadline",
        }
    }

    pub const fn is_cleanup_broker(self) -> bool {
        matches!(
            self,
            Self::CleanupBrokerGraceful
                | Self::CleanupBrokerForced
                | Self::CleanupBrokerWatchdog
                | Self::CleanupBrokerControlStall
                | Self::CleanupBrokerRepeatedDeadline
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SupervisorOutcome {
    Completed,
    ProtocolFailed,
    Crashed,
    Signaled,
    Stopped,
    Escalated,
    ControlFailed,
    Quarantined,
}

impl SupervisorOutcome {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::ProtocolFailed => "protocol_failed",
            Self::Crashed => "crashed",
            Self::Signaled => "signaled",
            Self::Stopped => "stopped",
            Self::Escalated => "escalated",
            Self::ControlFailed => "control_failed",
            Self::Quarantined => "quarantined",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SupervisorOracleError {
    #[error("accepted command {0} has no typed result")]
    UnresolvedCommand(u64),
    #[error("process {0} was not reaped")]
    LeakedProcess(Pid),
    #[error("stdout queue {queued} bytes (peak {peak}) exceeds actual bound {notional}")]
    QueueOverBound {
        queued: usize,
        notional: usize,
        peak: usize,
    },
    #[error("stderr retained {0} bytes exceeds limit")]
    StderrOverBound(usize),
    #[error("cleanup ended in non-terminal stage {}", .0.label())]
    CleanupNotTerminal(CleanupStage),
    #[error("process {pid} ended in {}", .phase.label())]
    InvalidProcessPhase { pid: Pid, phase: ProcessPhase },
    #[error("trace has {0} records above limit {TRACE_LIMIT}")]
    TraceOverBound(usize),
    #[error("stale completion was committed")]
    StaleCompletionCommitted,
    #[error("wake signals {signals}, takes {takes}, notifications {notifications} inconsistent")]
    NotificationInconsistent {
        signals: u64,
        takes: u64,
        notifications: u64,
    },
    #[error("simulation kernel configuration is invalid: {0}")]
    KernelInit(#[source] KernelError),
    #[error("simulation kernel error: {0}")]
    Kernel(#[source] KernelError),
    #[error("cleanup broker error: {0}")]
    BrokerOwner(#[source] BrokerOwnerError),
    #[error("cleanup broker kernel error: {0}")]
    BrokerKernel(#[source] KernelError),
    #[error("cleanup broker reply codec mismatch: {}", .reply.describe())]
    BrokerReplyCodecMismatch { reply: BrokerReply },
    #[error("missing cleanup broker script step {index}")]
    MissingBrokerScriptStep { index: usize },
    #[error("supervisor fault {} is not a cleanup broker fault", .fault.name())]
    UnexpectedBrokerFault { fault: SupervisorFault },
    #[error(
        "cleanup broker did not reach completion (phase={phase:?}, reaped={reaped}, stages={stages:?})"
    )]
    MissingBrokerCompletion {
        phase: CleanupPhase,
        reaped: usize,
        stages: Vec<CleanupStage>,
    },
}

impl SupervisorOracleError {
    pub const fn is_retryable(&self) -> bool {
        false
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SupervisorEvent {
    Exec,
    WorkerCrash,
    WorkerOutput,
    ControlWrite,
    ControlDeadline,
    ChildExitNotification,
    CleanupGracefulDeadline,
    CleanupInterruptDeadline,
    CleanupKillDeadline,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandRecord {
    pub sequence: u64,
    pub kind: CommandKind,
    pub result: Option<Result<(), ControlWriteFault>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SupervisorSpec {
    pub seed: SimSeed,
    pub fault: SupervisorFault,
    pub policy: CleanupPolicy,
}

impl SupervisorSpec {
    pub fn new(seed: u64, fault: SupervisorFault) -> Self {
        Self {
            seed: SimSeed::new(seed),
            fault,
            policy: CleanupPolicy::new(DEFAULT_GRACEFUL_NS, DEFAULT_INTERRUPT_NS, DEFAULT_KILL_NS),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SupervisorReport {
    pub seed: SimSeed,
    pub fault: SupervisorFault,
    pub outcome: SupervisorOutcome,
    pub trace: Vec<String>,
    pub trace_hash: String,
    pub output_hash: String,
    pub commands: Vec<CommandRecord>,
    pub cleanup_stages: Vec<CleanupStage>,
    pub cleanup_effects: Vec<String>,
    pub cleanup_escalations: u32,
    pub virtual_time_ns: u64,
    pub steps: u32,
    pub protocol_failures: u64,
    pub stale_rejections: u64,
    pub duplicate_rejections: u64,
    pub wake_signals: u64,
    pub wake_takes: u64,
    pub notifications: u64,
    pub stdout_peak_bytes: usize,
    pub stdout_rejected_bytes: u64,
    pub stderr_bytes: usize,
    pub stderr_dropped: u64,
    pub process_reaped: usize,
    pub poisoned: bool,
    pub slow_consumer_latched: bool,
    pub session_errors: Vec<String>,
}

pub fn hash_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    encode_hex(&digest)
}

struct BoundedByteQueue {
    capacity: usize,
    bytes: VecDeque<u8>,
    peak: usize,
    rejected_bytes: u64,
}

impl BoundedByteQueue {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            bytes: VecDeque::new(),
            peak: 0,
            rejected_bytes: 0,
        }
    }

    fn push(&mut self, chunk: &[u8]) -> Result<(), usize> {
        if self.bytes.len() + chunk.len() > self.capacity {
            self.rejected_bytes = self.rejected_bytes.saturating_add(chunk.len() as u64);
            return Err(chunk.len());
        }
        self.bytes.extend(chunk.iter().copied());
        self.peak = self.peak.max(self.bytes.len());
        Ok(())
    }

    fn drain(&mut self) -> Vec<u8> {
        let drained = self.bytes.iter().copied().collect();
        self.bytes.clear();
        drained
    }
}

pub(crate) struct SupervisorMachine {
    spec: SupervisorSpec,
    rng: DetRng,
    kernel: SimKernel<SupervisorEvent>,
    table: ProcessTable,
    cleanup: CleanupOwner,
    control: ControlPipeCore,
    supervisor_decoder: FrameDecoder,
    worker_decoder: FrameDecoder,
    process: Option<Pid>,
    pgid: Option<Pid>,
    generation: u64,
    next_command_sequence: u64,
    commands: Vec<CommandRecord>,
    command_kinds: VecDeque<CommandKind>,
    outbound: Vec<u8>,
    outbound_offset: usize,
    active_command: bool,
    stdout_queue: BoundedByteQueue,
    stderr: String,
    stderr_dropped: u64,
    worker_pending_output: Vec<u8>,
    worker_output_offset: usize,
    worker_output_scheduled: bool,
    worker_expected_exit: Option<ExitStatus>,
    worker_ignores_interrupt: bool,
    worker_signaled: bool,
    worker_crashed: bool,
    control_failure: bool,
    exit_notified: bool,
    finished_received: bool,
    ready_received: bool,
    protocol_error: Option<String>,
    protocol_failures: u64,
    stale_rejections: u64,
    duplicate_rejections: u64,
    reply_sequence: u64,
    last_accepted_reply: Option<u64>,
    stale_prefix: bool,
    scheduled_wakes: Vec<WakeId>,
    completed_at_ns: Option<u64>,
    cleanup_stages: Vec<CleanupStage>,
    cleanup_effects: Vec<String>,
    cleanup_started: bool,
    cleanup_finished: bool,
    poisoned: bool,
    slow_consumer_error: bool,
    wake_set: WakeSet,
    wake_signals: u64,
    wake_takes: u64,
    notifications: u64,
    session_errors: Vec<String>,
    trace: Vec<String>,
    steps: u32,
    complete: bool,
}

impl SupervisorMachine {
    fn new(spec: SupervisorSpec) -> Result<Self, SupervisorOracleError> {
        let clock = SimClock::new(SimTime::ZERO);
        let kernel = SimKernel::new(clock, 128).map_err(SupervisorOracleError::KernelInit)?;
        let cleanup = CleanupOwner::new(spec.policy);
        let stale_prefix = matches!(spec.fault, SupervisorFault::StaleReply);
        let rng = RngStream::new(spec.seed, RngDomain::Supervisor, WORKER, 0).generator();
        Ok(Self {
            spec,
            rng,
            kernel,
            table: ProcessTable::new(),
            cleanup,
            control: ControlPipeCore::new(
                CONTROL_TIMEOUT_NS,
                capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES,
                capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES,
            ),
            supervisor_decoder: FrameDecoder::new(
                capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES,
                65536,
            ),
            worker_decoder: FrameDecoder::new(
                capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES,
                65536,
            ),
            process: None,
            pgid: None,
            generation: 1,
            next_command_sequence: 1,
            commands: Vec::new(),
            command_kinds: VecDeque::new(),
            outbound: Vec::new(),
            outbound_offset: 0,
            active_command: false,
            stdout_queue: BoundedByteQueue::new(STDOUT_CAPACITY),
            stderr: String::new(),
            stderr_dropped: 0,
            worker_pending_output: Vec::new(),
            worker_output_offset: 0,
            worker_output_scheduled: false,
            worker_expected_exit: None,
            worker_ignores_interrupt: false,
            worker_signaled: false,
            worker_crashed: false,
            control_failure: false,
            exit_notified: false,
            finished_received: false,
            ready_received: false,
            protocol_error: None,
            protocol_failures: 0,
            stale_rejections: 0,
            duplicate_rejections: 0,
            reply_sequence: 0,
            last_accepted_reply: None,
            stale_prefix,
            scheduled_wakes: Vec::new(),
            completed_at_ns: None,
            cleanup_stages: vec![CleanupStage::Idle],
            cleanup_effects: Vec::new(),
            cleanup_started: false,
            cleanup_finished: false,
            poisoned: false,
            slow_consumer_error: false,
            wake_set: WakeSet::new(),
            wake_signals: 0,
            wake_takes: 0,
            notifications: 0,
            session_errors: Vec::new(),
            trace: Vec::new(),
            steps: 0,
            complete: false,
        })
    }

    fn now_ns(&self) -> u64 {
        self.kernel.now().nanoseconds()
    }

    fn trace(&mut self, kind: &str, detail: impl AsRef<str>) {
        if self.trace.len() >= TRACE_LIMIT {
            return;
        }
        self.trace
            .push(format!("{}|{}|{}", self.now_ns(), kind, detail.as_ref()));
    }

    fn schedule(&mut self, actor: ActorId, delay_ns: u64, event: SupervisorEvent) {
        let jitter = self.rng.below(2);
        let deadline = SimTime::from_nanoseconds(
            self.now_ns()
                .saturating_add(delay_ns.saturating_add(jitter)),
        );
        if let Ok(id) = self.kernel.schedule(actor, WakeAt::new(deadline), event) {
            self.scheduled_wakes.push(id);
        }
    }

    fn schedule_at(&mut self, actor: ActorId, deadline_ns: u64, event: SupervisorEvent) {
        if let Ok(id) = self.kernel.schedule(
            actor,
            WakeAt::new(SimTime::from_nanoseconds(deadline_ns)),
            event,
        ) {
            self.scheduled_wakes.push(id);
        }
    }

    fn mark_complete(&mut self) {
        self.cleanup_finished = true;
        self.complete = true;
        if self.completed_at_ns.is_none() {
            self.completed_at_ns = Some(self.now_ns());
        }
        for id in self.scheduled_wakes.drain(..) {
            let _ = self.kernel.cancel(id);
        }
    }

    fn signal_wake(&mut self, reason: SupervisorWake) {
        if self.wake_set.signal(reason) {
            self.wake_signals = self.wake_signals.saturating_add(1);
        }
    }

    fn take_wakes(&mut self, context: &str) {
        if let Some(reasons) = self.wake_set.take() {
            self.wake_takes = self.wake_takes.saturating_add(1);
            self.notifications = self.notifications.saturating_add(1);
            self.trace("wake", format!("{context}:0x{reasons:02x}"));
        }
    }

    fn accept_command(&mut self, kind: CommandKind) {
        let sequence = self.next_command_sequence;
        self.next_command_sequence = self.next_command_sequence.saturating_add(1);
        self.commands.push(CommandRecord {
            sequence,
            kind,
            result: None,
        });
        self.trace("command_accept", format!("{sequence}:{}", kind.label()));
    }

    fn resolve_command(&mut self, kind: CommandKind, result: Result<(), ControlWriteFault>) {
        let resolved_sequence = self
            .commands
            .iter_mut()
            .find(|record| record.result.is_none() && record.kind == kind)
            .map(|record| {
                record.result = Some(result);
                record.sequence
            });
        if let Some(sequence) = resolved_sequence {
            let detail = match result {
                Ok(()) => "delivered".to_owned(),
                Err(error) => format!("failed:{}", error.name()),
            };
            self.trace("command_result", format!("{sequence}:{detail}"));
        }
    }

    fn fail_unresolved_commands(&mut self) {
        let failed: Vec<u64> = self
            .commands
            .iter()
            .filter(|record| record.result.is_none())
            .map(|record| record.sequence)
            .collect();
        for sequence in failed {
            if let Some(record) = self
                .commands
                .iter_mut()
                .find(|record| record.sequence == sequence)
            {
                record.result = Some(Err(ControlWriteFault::Closed));
                self.trace(
                    "command_result",
                    format!("{sequence}:worker_failed_before_delivery"),
                );
            }
        }
    }

    fn push_stderr(&mut self, text: &str) {
        for character in text.chars().chain(std::iter::once('\n')) {
            if self.stderr.len() + character.len_utf8() > STDERR_LIMIT {
                self.stderr_dropped = self.stderr_dropped.saturating_add(1);
                continue;
            }
            self.stderr.push(character);
        }
    }

    fn emit_worker_bytes(&mut self, bytes: &[u8]) {
        self.worker_pending_output.extend_from_slice(bytes);
        if !self.worker_output_scheduled {
            self.worker_output_scheduled = true;
            self.schedule(WORKER, WORKER_STEP_NS, SupervisorEvent::WorkerOutput);
        }
    }

    fn submit_next_command(&mut self) {
        if self.active_command {
            return;
        }
        let Some(kind) = self.command_kinds.pop_front() else {
            if !self.cleanup_started {
                let protocol_failure = self.protocol_error.is_some();
                self.begin_stop(true, protocol_failure);
            }
            return;
        };
        self.accept_command(kind);
        let bytes = match capture_protocol_core::encode_command(kind, "", 0) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.protocol_error = Some(format!("command encoding failed: {error}"));
                self.resolve_command(kind, Err(ControlWriteFault::WriteZero));
                return;
            }
        };
        let now = self.now_ns();
        match self.control.enqueue(&bytes, now) {
            Ok(()) => {
                self.outbound = bytes;
                self.outbound_offset = 0;
                self.active_command = true;
                self.trace("control_enqueue", kind.label());
                if matches!(self.spec.fault, SupervisorFault::StalledControl) {
                    self.schedule(WORKER, WORKER_STEP_NS, SupervisorEvent::ControlWrite);
                    self.schedule(
                        SUPERVISOR,
                        CONTROL_TIMEOUT_NS,
                        SupervisorEvent::ControlDeadline,
                    );
                } else {
                    self.schedule(WORKER, WORKER_STEP_NS, SupervisorEvent::ControlWrite);
                }
            }
            Err(error) => {
                self.control_failure = true;
                self.resolve_command(kind, Err(error));
                self.submit_next_command();
            }
        }
    }

    fn take_outbound_chunk(&mut self, written: usize) -> Option<Vec<u8>> {
        let end = self.outbound_offset.checked_add(written)?;
        let chunk = self.outbound.get(self.outbound_offset..end)?.to_vec();
        self.outbound_offset = end;
        Some(chunk)
    }

    fn take_worker_output_chunk(&mut self, take: usize) -> Option<Vec<u8>> {
        let end = self.worker_output_offset.checked_add(take)?;
        let chunk = self
            .worker_pending_output
            .get(self.worker_output_offset..end)?
            .to_vec();
        self.worker_output_offset = end;
        Some(chunk)
    }

    fn latch_protocol_failure(&mut self, message: &'static str) {
        self.protocol_failures = self.protocol_failures.saturating_add(1);
        self.protocol_error = Some(message.to_owned());
        self.complete = true;
    }

    fn poll_control_write(&mut self) {
        if !self.active_command {
            self.submit_next_command();
            return;
        }
        let capacity = if matches!(self.spec.fault, SupervisorFault::StalledControl) {
            0
        } else {
            7
        };
        let now = self.now_ns();
        match self.control.poll_write(capacity, now) {
            Ok(WriteProgress::Complete { written }) => {
                let Some(chunk) = self.take_outbound_chunk(written) else {
                    self.latch_protocol_failure("control write range exceeded outbound buffer");
                    return;
                };
                self.feed_worker_control(&chunk);
                let kind = self
                    .commands
                    .iter()
                    .rev()
                    .find(|record| record.result.is_none())
                    .map(|record| record.kind);
                if let Some(kind) = kind {
                    self.resolve_command(kind, Ok(()));
                }
                self.active_command = false;
                self.outbound.clear();
                self.outbound_offset = 0;
                self.trace("control_delivered", format!("{}bytes", written));
                self.signal_wake(SupervisorWake::Control);
                self.submit_next_command();
            }
            Ok(WriteProgress::Partial { written, remaining }) => {
                let Some(chunk) = self.take_outbound_chunk(written) else {
                    self.latch_protocol_failure("control write range exceeded outbound buffer");
                    return;
                };
                self.feed_worker_control(&chunk);
                self.trace("control_partial", format!("{written}/{remaining}"));
                self.schedule(WORKER, WORKER_STEP_NS, SupervisorEvent::ControlWrite);
            }
            Ok(WriteProgress::WouldBlock { remaining }) => {
                self.trace("control_would_block", format!("{remaining}"));
                self.schedule(WORKER, WORKER_STEP_NS, SupervisorEvent::ControlWrite);
            }
            Err(error) => {
                self.control_failure = true;
                let kind = self
                    .commands
                    .iter()
                    .rev()
                    .find(|record| record.result.is_none())
                    .map(|record| record.kind);
                if let Some(kind) = kind {
                    self.resolve_command(kind, Err(error));
                }
                self.active_command = false;
                self.outbound.clear();
                self.outbound_offset = 0;
                self.trace("control_fault", error.name());
                self.signal_wake(SupervisorWake::Control);
                self.submit_next_command();
            }
        }
    }

    fn feed_worker_control(&mut self, chunk: &[u8]) {
        let mut messages = Vec::new();
        if let Err(error) = self.worker_decoder.feed(chunk, &mut messages) {
            self.protocol_failures = self.protocol_failures.saturating_add(1);
            self.trace("worker_control_frame_fault", error.to_string());
            return;
        }
        for message in messages {
            match message {
                CommonMessage::Command(command) => {
                    self.trace("worker_command", command.kind.label());
                    if command.kind == CommandKind::Shutdown {
                        self.worker_receives_shutdown();
                    }
                }
                other => {
                    self.trace("worker_unexpected_kind", message_kind(&other));
                    self.protocol_error = Some(format!(
                        "worker control pipe received {}",
                        message_kind(&other)
                    ));
                }
            }
        }
    }

    fn worker_receives_shutdown(&mut self) {
        match self.spec.fault {
            SupervisorFault::ChildHang | SupervisorFault::CleanupEscalation => {
                self.trace("worker_shutdown_ignored", self.spec.fault.name());
            }
            SupervisorFault::ChildCrash | SupervisorFault::ChildSignal => {}
            _ => {
                if !self.finished_received {
                    self.finished_received = true;
                    if let Ok(bytes) = capture_protocol_core::encode_session_finished(0, 0.0, None)
                    {
                        self.emit_worker_bytes(&bytes);
                    }
                }
                self.worker_expected_exit = Some(ExitStatus::Code(0));
                self.trace("worker_shutdown_ack", "finished");
            }
        }
    }

    fn handle_worker_output(&mut self) {
        self.worker_output_scheduled = false;
        if self.worker_output_offset >= self.worker_pending_output.len() {
            self.worker_pending_output.clear();
            self.worker_output_offset = 0;
            if let Some(status) = self.worker_expected_exit.take() {
                self.worker_exit(status);
            }
            return;
        }
        let fault_chunk = match self.spec.fault {
            SupervisorFault::TruncatedFrame
                if self.ready_received && self.protocol_error.is_none() =>
            {
                Some(vec![0x10, 0x00, 0x00])
            }
            SupervisorFault::OversizedFrame
                if self.ready_received && self.protocol_error.is_none() =>
            {
                Some(vec![0xff, 0xff, 0xff, 0xff])
            }
            SupervisorFault::MalformedFrame
                if self.ready_received && self.protocol_error.is_none() =>
            {
                let mut bytes = vec![8, 0, 0, 0];
                bytes.extend_from_slice(&[0u8; 8]);
                Some(bytes)
            }
            _ => None,
        };
        if let Some(chunk) = fault_chunk {
            self.protocol_failures = self.protocol_failures.saturating_add(1);
            self.supervisor_decoder =
                FrameDecoder::new(capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES, 65536);
            self.trace("worker_emit_fault", self.spec.fault.name());
            if let Err(error) = self.stdout_queue.push(&chunk) {
                self.slow_consumer_error = true;
                self.trace("stdout_queue_full", format!("{error}"));
            }
            self.drain_stdout();
            self.begin_stop(false, true);
            self.worker_pending_output.clear();
            self.worker_output_offset = 0;
            return;
        }
        let remaining = self.worker_pending_output.len() - self.worker_output_offset;
        let max_chunk = 3 + usize::try_from(self.rng.below(3)).unwrap_or(0);
        let take = remaining.min(max_chunk);
        let Some(chunk) = self.take_worker_output_chunk(take) else {
            self.latch_protocol_failure("worker output range exceeded pending buffer");
            return;
        };
        match self.stdout_queue.push(&chunk) {
            Ok(()) => {
                self.trace("worker_chunk", format!("{take}bytes"));
                self.drain_stdout();
            }
            Err(bytes) => {
                self.slow_consumer_error = true;
                self.trace("stdout_queue_full", format!("{bytes}bytes"));
            }
        }
        if self.worker_output_offset >= self.worker_pending_output.len() {
            self.worker_pending_output.clear();
            self.worker_output_offset = 0;
            if let Some(status) = self.worker_expected_exit.take() {
                self.worker_exit(status);
            }
        } else if !self.worker_output_scheduled {
            self.worker_output_scheduled = true;
            self.schedule(WORKER, WORKER_STEP_NS, SupervisorEvent::WorkerOutput);
        }
    }

    fn drain_stdout(&mut self) {
        let drained = self.stdout_queue.drain();
        if drained.is_empty() {
            return;
        }
        let mut messages = Vec::new();
        match self.supervisor_decoder.feed(&drained, &mut messages) {
            Ok(()) => {
                for message in messages {
                    self.accept_supervisor_message(message);
                }
            }
            Err(error) => {
                self.protocol_failures = self.protocol_failures.saturating_add(1);
                self.protocol_error = Some(error.to_string());
                self.trace("supervisor_frame_fault", error.to_string());
                self.signal_wake(SupervisorWake::StdoutEof);
                self.begin_stop(false, true);
            }
        }
    }

    fn accept_supervisor_message(&mut self, message: CommonMessage) {
        match message {
            CommonMessage::Ready { source, .. } => {
                self.ready_received = true;
                self.trace("supervisor_ready", source.label());
                self.signal_wake(SupervisorWake::StdoutState);
            }
            CommonMessage::Finished {
                total_events,
                error,
                ..
            } => {
                self.finished_received = true;
                self.reply_sequence = self.reply_sequence.saturating_add(1);
                let sequence = self.reply_sequence;
                if self.stale_prefix {
                    self.stale_prefix = false;
                    if self.consider_reply(0, sequence) == ReplyDisposition::StaleGeneration {
                        self.stale_rejections = self.stale_rejections.saturating_add(1);
                        self.trace("stale_reply_rejected", "generation=0");
                    }
                }
                match self.consider_reply(self.generation, sequence) {
                    ReplyDisposition::Accepted => {
                        self.trace("finished_accepted", format!("events={total_events}"));
                        if self.consider_reply(self.generation, sequence)
                            == ReplyDisposition::Duplicate
                        {
                            self.duplicate_rejections = self.duplicate_rejections.saturating_add(1);
                            self.trace("duplicate_reply_rejected", format!("sequence={sequence}"));
                        }
                    }
                    ReplyDisposition::StaleGeneration | ReplyDisposition::Duplicate => {
                        self.stale_rejections = self.stale_rejections.saturating_add(1);
                    }
                }
                if let Some(error) = error {
                    self.session_errors.push(error);
                }
                self.signal_wake(SupervisorWake::StdoutState);
            }
            CommonMessage::Error { category, message } => {
                self.session_errors.push(format!("{category}:{message}"));
                self.signal_wake(SupervisorWake::StdoutState);
            }
            other => {
                let kind = message_kind(&other);
                self.trace("supervisor_message", kind);
                self.signal_wake(SupervisorWake::StdoutState);
            }
        }
    }

    fn consider_reply(&mut self, generation: u64, sequence: u64) -> ReplyDisposition {
        if generation != self.generation {
            return ReplyDisposition::StaleGeneration;
        }
        if sequence == 0 || sequence > self.reply_sequence {
            return ReplyDisposition::StaleGeneration;
        }
        if self.last_accepted_reply == Some(sequence)
            || sequence < self.last_accepted_reply.unwrap_or(0)
        {
            return ReplyDisposition::Duplicate;
        }
        self.last_accepted_reply = Some(sequence);
        ReplyDisposition::Accepted
    }

    fn begin_stop(&mut self, operator_stop: bool, protocol_failure: bool) {
        if self.cleanup_started {
            return;
        }
        self.cleanup_started = true;
        self.signal_wake(SupervisorWake::Shutdown);
        self.take_wakes("stop_request");
        if matches!(self.spec.fault, SupervisorFault::PoisonedLock) {
            self.poison_cleanup();
            return;
        }
        let request_now = self.now_ns();
        match self.cleanup.apply(
            CleanupEvent::Request {
                now_ns: request_now,
            },
            request_now,
        ) {
            Ok(effect) => self.record_effect(effect),
            Err(error) => {
                self.cleanup_effects.push(format!("error:{}", error));
                self.worker_ignores_interrupt = true;
            }
        }
        let _ = operator_stop;
        if !protocol_failure {
            if matches!(self.spec.fault, SupervisorFault::BrokenPipe) {
                self.control.peer_closed();
            }
            let kind = CommandKind::Shutdown;
            self.accept_command(kind);
            let bytes = match capture_protocol_core::encode_command(kind, "", 0) {
                Ok(bytes) => bytes,
                Err(error) => {
                    self.protocol_error =
                        Some(format!("shutdown command encoding failed: {error}"));
                    self.protocol_failures = self.protocol_failures.saturating_add(1);
                    self.resolve_command(kind, Err(ControlWriteFault::WriteZero));
                    self.trace("shutdown_encode_failed", error.to_string());
                    self.schedule_cleanup_deadline();
                    return;
                }
            };
            let shutdown_now = self.now_ns();
            match self.control.enqueue(&bytes, shutdown_now) {
                Ok(()) => {
                    self.outbound = bytes;
                    self.outbound_offset = 0;
                    self.active_command = true;
                    self.schedule(WORKER, WORKER_STEP_NS, SupervisorEvent::ControlWrite);
                }
                Err(error) => {
                    self.control_failure = true;
                    self.resolve_command(kind, Err(error));
                    self.trace("shutdown_delivery_failed", error.name());
                }
            }
        }
        self.schedule_cleanup_deadline();
    }

    fn schedule_cleanup_deadline(&mut self) {
        let Some(deadline) = self.cleanup.stage().deadline_ns() else {
            return;
        };
        let event = match self.cleanup.stage() {
            CleanupStage::Graceful { .. } => SupervisorEvent::CleanupGracefulDeadline,
            CleanupStage::Interrupt { .. } => SupervisorEvent::CleanupInterruptDeadline,
            CleanupStage::Kill { .. } => SupervisorEvent::CleanupKillDeadline,
            _ => return,
        };
        let actor = if matches!(self.cleanup.stage(), CleanupStage::Graceful { .. }) {
            SUPERVISOR
        } else {
            CLEANUP
        };
        self.schedule_at(actor, deadline, event);
    }

    fn poison_cleanup(&mut self) {
        let now = self.now_ns();
        if let Err(error) = self.cleanup.apply(CleanupEvent::LockPoisoned, now) {
            self.poisoned = true;
            self.cleanup_effects.push(format!("error:{}", error));
            self.trace("cleanup_poisoned", error.to_string());
        }
        if let Some(pgid) = self.pgid {
            let members = self.table.terminate_group(pgid, Signal::Kill);
            self.trace("group_kill", format!("{}members", members.len()));
            match self.table.reap_all_exited() {
                Ok(reaped) => {
                    for (pid, status) in reaped {
                        self.trace("reaped", format!("{pid}:{}", exit_label(status)));
                    }
                }
                Err(error) => {
                    self.cleanup_effects.push(format!("reap_error:{error}"));
                    self.trace("reap_error", error.to_string());
                }
            }
        }
        self.fail_unresolved_commands();
        self.mark_complete();
    }

    fn record_effect(&mut self, effect: CleanupEffect) {
        self.cleanup_stages.push(self.cleanup.stage());
        let label = match effect {
            CleanupEffect::SendShutdown => "send_shutdown".to_owned(),
            CleanupEffect::SignalProcessGroup(signal) => format!("signal_group:{}", signal.name()),
            CleanupEffect::ReapProcesses => "reap_processes".to_owned(),
            CleanupEffect::Complete => "complete".to_owned(),
            CleanupEffect::TimedOut => "timed_out".to_owned(),
            CleanupEffect::Rejected => "rejected".to_owned(),
        };
        self.cleanup_effects.push(label.clone());
        self.trace("cleanup_effect", label);
    }

    fn cleanup_event(&mut self, event: CleanupEvent) {
        let now = self.now_ns();
        match self.cleanup.apply(event, now) {
            Ok(effect) => {
                self.record_effect(effect);
                match effect {
                    CleanupEffect::SignalProcessGroup(signal) => {
                        if let Some(pgid) = self.pgid {
                            if matches!(signal, Signal::Interrupt) {
                                let members =
                                    self.table.deliver_signal_to_group(pgid, Signal::Interrupt);
                                self.trace("group_interrupt", format!("{}members", members.len()));
                                if !self.worker_ignores_interrupt {
                                    self.terminate_members(pgid, Signal::Interrupt);
                                }
                            } else {
                                self.terminate_members(pgid, signal);
                            }
                        }
                    }
                    CleanupEffect::ReapProcesses => self.reap_processes(),
                    CleanupEffect::TimedOut => {
                        self.fail_unresolved_commands();
                        self.mark_complete();
                    }
                    CleanupEffect::SendShutdown
                    | CleanupEffect::Complete
                    | CleanupEffect::Rejected => {}
                }
            }
            Err(error) => {
                self.cleanup_effects.push(format!("error:{}", error));
                self.trace("cleanup_error", error.to_string());
            }
        }
        if !self.cleanup_finished {
            self.schedule_cleanup_deadline();
        }
    }

    fn terminate_members(&mut self, pgid: Pid, signal: Signal) {
        let members = self.table.terminate_group(pgid, signal);
        self.trace(
            "group_terminate",
            format!("{}:{}", signal.name(), members.len()),
        );
        if let Some(worker) = self.process
            && !self.exit_notified
            && self
                .table
                .record(worker)
                .is_some_and(|record| matches!(record.phase, ProcessPhase::Exited(_)))
        {
            self.schedule(SUPERVISOR, 1, SupervisorEvent::ChildExitNotification);
        }
    }

    fn worker_exit(&mut self, status: ExitStatus) {
        let Some(pid) = self.process else {
            return;
        };
        if self
            .table
            .record(pid)
            .is_some_and(|record| record.phase.is_live())
        {
            match self.table.transition(pid, ProcessEvent::Exit(status)) {
                Ok(_) => {
                    match status {
                        ExitStatus::Signal(_) => self.worker_signaled = true,
                        ExitStatus::Code(code) if code != 0 => self.worker_crashed = true,
                        ExitStatus::Code(_) => {}
                    }
                    self.trace("worker_exit", exit_label(status));
                    if !self.exit_notified {
                        self.schedule(SUPERVISOR, 1, SupervisorEvent::ChildExitNotification);
                    }
                }
                Err(error) => {
                    self.protocol_error = Some(format!("worker exit transition failed: {error}"));
                    self.complete = true;
                }
            }
        }
    }

    fn handle_child_exit(&mut self) {
        self.exit_notified = true;
        self.signal_wake(SupervisorWake::ChildExit);
        self.take_wakes("child_exit");
        if !self.cleanup_started {
            self.begin_stop(false, self.protocol_error.is_some());
            return;
        }
        if self.poisoned {
            self.fail_unresolved_commands();
            self.mark_complete();
            return;
        }
        if let Some(pgid) = self.pgid {
            let live = self.table.deliver_signal_to_group(pgid, Signal::Interrupt);
            if !live.is_empty() {
                self.trace("lingering_group_signal", format!("{}members", live.len()));
                self.terminate_members(pgid, Signal::Interrupt);
            }
        }
        self.cleanup_event(CleanupEvent::WorkerExited);
    }

    fn reap_processes(&mut self) {
        match self.table.reap_all_exited() {
            Ok(reaped) => {
                for (pid, status) in reaped {
                    self.trace("reaped", format!("{pid}:{}", exit_label(status)));
                }
            }
            Err(error) => {
                self.cleanup_effects.push(format!("reap_error:{}", error));
            }
        }
        let unreaped = self.table.unreaped_pids();
        if unreaped.is_empty() {
            if !self.poisoned {
                self.cleanup_event(CleanupEvent::ReapComplete);
            }
            self.fail_unresolved_commands();
            self.mark_complete();
        } else {
            self.trace("unreaped_pids", format!("{}", unreaped.len()));
        }
    }

    fn start_worker(&mut self) {
        let pid = match self.table.spawn(self.generation) {
            Ok(pid) => pid,
            Err(error) => {
                self.protocol_error = Some(error.to_string());
                self.complete = true;
                return;
            }
        };
        self.process = Some(pid);
        self.pgid = Some(pid);
        self.trace("worker_spawn", format!("pid={pid}"));
        if matches!(self.spec.fault, SupervisorFault::GrandchildLeak) {
            match self.table.spawn_descendant(pid, self.generation) {
                Ok(descendant) => {
                    self.trace("grandchild_spawn", format!("pid={descendant}"));
                    if let Err(error) = self.table.transition(descendant, ProcessEvent::Exec) {
                        self.protocol_error =
                            Some(format!("grandchild exec transition failed: {error}"));
                        self.complete = true;
                    }
                }
                Err(error) => self.trace("grandchild_error", error.to_string()),
            }
        }
        self.schedule(SUPERVISOR, WORKER_STEP_NS, SupervisorEvent::Exec);
    }

    fn handle_exec(&mut self) {
        let Some(pid) = self.process else {
            return;
        };
        if self.table.transition(pid, ProcessEvent::Exec).is_err() {
            self.protocol_error = Some("worker exec transition failed".into());
            self.complete = true;
            return;
        }
        self.trace("worker_exec", format!("pid={pid}"));
        match self.spec.fault {
            SupervisorFault::ChildHang => {
                self.worker_ignores_interrupt = false;
            }
            SupervisorFault::CleanupEscalation => {
                self.worker_ignores_interrupt = true;
            }
            SupervisorFault::ChildCrash => {
                self.schedule(WORKER, WORKER_CRASH_DELAY_NS, SupervisorEvent::WorkerCrash);
            }
            SupervisorFault::ChildSignal => {
                self.schedule(WORKER, WORKER_CRASH_DELAY_NS, SupervisorEvent::WorkerCrash);
            }
            _ => {}
        }
        if matches!(self.spec.fault, SupervisorFault::SlowConsumer) {
            let burst = vec![b'x'; STDOUT_CAPACITY + 1];
            match self.stdout_queue.push(&burst) {
                Ok(()) => {}
                Err(bytes) => {
                    self.slow_consumer_error = true;
                    self.trace("stdout_queue_full", format!("{bytes}bytes"));
                }
            }
        }
        if let Ok(ready) = capture_protocol_core::encode_session_ready(Source::Synthetic, None, 0) {
            self.emit_worker_bytes(&ready);
        }
        if let Ok(error) =
            capture_protocol_core::encode_session_error("protocol", "simulated warning")
        {
            self.emit_worker_bytes(&error);
        }
        self.push_stderr("worker started");
        self.signal_wake(SupervisorWake::StdoutState);
        self.take_wakes("exec");
        self.ready_received = false;
        self.after_ready_commands();
    }

    fn after_ready_commands(&mut self) {
        self.command_kinds.clear();
        if self.spec.seed.value() % 2 == 0 {
            self.command_kinds.push_back(CommandKind::PausePreview);
            self.command_kinds.push_back(CommandKind::ResumePreview);
        } else {
            self.command_kinds.push_back(CommandKind::ResumePreview);
            self.command_kinds.push_back(CommandKind::PausePreview);
        }
        self.submit_next_command();
    }

    fn handle_worker_crash(&mut self) {
        let status = if matches!(self.spec.fault, SupervisorFault::ChildSignal) {
            ExitStatus::Signal(Signal::Kill)
        } else {
            ExitStatus::Code(1)
        };
        self.trace("worker_crash", exit_label(status));
        self.worker_exit(status);
        self.begin_stop(false, false);
    }

    fn handle_cleanup_deadline(&mut self, event: SupervisorEvent) {
        let now = self.now_ns();
        let cleanup_event = match event {
            SupervisorEvent::CleanupGracefulDeadline => {
                CleanupEvent::GracefulDeadline { now_ns: now }
            }
            SupervisorEvent::CleanupInterruptDeadline => {
                CleanupEvent::InterruptDeadline { now_ns: now }
            }
            SupervisorEvent::CleanupKillDeadline => CleanupEvent::KillDeadline { now_ns: now },
            _ => return,
        };
        self.cleanup_event(cleanup_event);
    }

    fn handle_control_deadline(&mut self) {
        if !self.active_command {
            return;
        }
        let now = self.now_ns();
        if self
            .control
            .deadline_ns()
            .is_some_and(|deadline| now >= deadline)
            && let Err(error) = self.control.poll_write(0, now)
        {
            self.control_failure = true;
            let kind = self
                .commands
                .iter()
                .rev()
                .find(|record| record.result.is_none())
                .map(|record| record.kind);
            if let Some(kind) = kind {
                self.resolve_command(kind, Err(error));
            }
            self.active_command = false;
            self.outbound.clear();
            self.outbound_offset = 0;
            self.trace("control_timeout", error.name());
            self.signal_wake(SupervisorWake::Control);
            self.take_wakes("control_timeout");
            self.begin_stop(true, false);
        }
    }

    pub(crate) fn prepare(spec: SupervisorSpec) -> Result<Self, SupervisorOracleError> {
        let mut machine = Self::new(spec)?;
        machine.trace(
            "spec",
            format!(
                "{}:{}",
                machine.spec.seed.value(),
                machine.spec.fault.name()
            ),
        );
        machine.start_worker();
        Ok(machine)
    }

    pub(crate) fn is_complete(&self) -> bool {
        self.complete
    }

    pub(crate) fn next_wake_deadline_ns(&self) -> Option<u64> {
        self.kernel
            .next_deadline()
            .map(|deadline| deadline.nanoseconds())
    }

    pub(crate) fn step_one(&mut self) -> Result<bool, SupervisorOracleError> {
        if self.complete {
            return Ok(false);
        }
        let wake = match self.kernel.pop_next() {
            Ok(Some(wake)) => wake,
            Ok(None) => return Ok(false),
            Err(error) => return Err(SupervisorOracleError::Kernel(error)),
        };
        self.steps = self.steps.saturating_add(1);
        if self.steps > MAX_STEPS {
            self.trace("step_limit", "exceeded");
            return Ok(false);
        }
        let event = *wake.payload();
        self.trace("event", event_name(event));
        match event {
            SupervisorEvent::Exec => self.handle_exec(),
            SupervisorEvent::WorkerCrash => self.handle_worker_crash(),
            SupervisorEvent::WorkerOutput => self.handle_worker_output(),
            SupervisorEvent::ControlWrite => self.poll_control_write(),
            SupervisorEvent::ControlDeadline => self.handle_control_deadline(),
            SupervisorEvent::ChildExitNotification => self.handle_child_exit(),
            SupervisorEvent::CleanupGracefulDeadline
            | SupervisorEvent::CleanupInterruptDeadline
            | SupervisorEvent::CleanupKillDeadline => self.handle_cleanup_deadline(event),
        }
        if !self.complete && self.cleanup_finished {
            self.complete = true;
        }
        if !self.cleanup_finished && self.poisoned {
            self.complete = true;
        }
        Ok(true)
    }

    pub(crate) fn finish(mut self) -> SupervisorReport {
        if !self.complete && self.cleanup_finished {
            self.complete = true;
        }
        if !self.cleanup_finished && self.poisoned {
            self.complete = true;
        }
        self.finish_report()
    }

    fn outcome(&self) -> SupervisorOutcome {
        if self.poisoned {
            return SupervisorOutcome::Quarantined;
        }
        if self.worker_signaled {
            return SupervisorOutcome::Signaled;
        }
        if self.worker_crashed {
            return SupervisorOutcome::Crashed;
        }
        if self.protocol_error.is_some() {
            return SupervisorOutcome::ProtocolFailed;
        }
        if self.control_failure {
            return SupervisorOutcome::ControlFailed;
        }
        if self.cleanup.escalations() > 0 {
            return SupervisorOutcome::Escalated;
        }
        SupervisorOutcome::Completed
    }

    fn finish_report(mut self) -> SupervisorReport {
        if matches!(self.spec.fault, SupervisorFault::TruncatedFrame)
            && self.supervisor_decoder.pending_bytes() > 0
            && self.protocol_error.is_none()
            && let Err(error) = self.supervisor_decoder.finish()
        {
            self.protocol_failures = self.protocol_failures.saturating_add(1);
            self.protocol_error = Some(error.to_string());
            self.trace("supervisor_frame_eof_fault", error.to_string());
        }
        if !self.cleanup_started {
            let protocol_failure = self.protocol_error.is_some();
            self.begin_stop(false, protocol_failure);
        }
        self.fail_unresolved_commands();
        let outcome = self.outcome();
        let trace_bytes = self.trace.join("\n").into_bytes();
        let trace_hash = hash_hex(&trace_bytes);
        let mut output = Vec::new();
        output.extend_from_slice(outcome.name().as_bytes());
        output.push(b'\n');
        for command in &self.commands {
            let label = match command.result {
                Some(Ok(())) => "ok".to_owned(),
                Some(Err(error)) => error.name().to_owned(),
                None => "unresolved".to_owned(),
            };
            output.extend_from_slice(
                format!("{}:{}:{label}\n", command.sequence, command.kind.label()).as_bytes(),
            );
        }
        output.extend_from_slice(trace_bytes.as_slice());
        let output_hash = hash_hex(&output);
        let virtual_time_ns = self.completed_at_ns.unwrap_or_else(|| self.now_ns());
        SupervisorReport {
            seed: self.spec.seed,
            fault: self.spec.fault,
            outcome,
            trace: self.trace,
            trace_hash,
            output_hash,
            commands: self.commands,
            cleanup_stages: self.cleanup_stages,
            cleanup_effects: self.cleanup_effects,
            cleanup_escalations: self.cleanup.escalations(),
            virtual_time_ns,
            steps: self.steps,
            protocol_failures: self.protocol_failures,
            stale_rejections: self.stale_rejections,
            duplicate_rejections: self.duplicate_rejections,
            wake_signals: self.wake_signals,
            wake_takes: self.wake_takes,
            notifications: self.notifications,
            stdout_peak_bytes: self.stdout_queue.peak,
            stdout_rejected_bytes: self.stdout_queue.rejected_bytes,
            stderr_bytes: self.stderr.len(),
            stderr_dropped: self.stderr_dropped,
            process_reaped: self.table.reaped_count(),
            poisoned: self.poisoned,
            slow_consumer_latched: self.slow_consumer_error,
            session_errors: self.session_errors,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplyDisposition {
    Accepted,
    StaleGeneration,
    Duplicate,
}

impl SupervisorReport {
    pub fn verify(&self) -> Result<(), SupervisorOracleError> {
        for command in &self.commands {
            if command.result.is_none() {
                return Err(SupervisorOracleError::UnresolvedCommand(command.sequence));
            }
        }
        if !self.poisoned && !matches!(self.cleanup_stages.last(), Some(CleanupStage::Complete)) {
            let stage = self
                .cleanup_stages
                .last()
                .copied()
                .unwrap_or(CleanupStage::Idle);
            if !matches!(stage, CleanupStage::TimedOut) {
                return Err(SupervisorOracleError::CleanupNotTerminal(stage));
            }
        }
        if self.trace.len() > TRACE_LIMIT {
            return Err(SupervisorOracleError::TraceOverBound(self.trace.len()));
        }
        if self.stdout_peak_bytes > STDOUT_CAPACITY {
            return Err(SupervisorOracleError::QueueOverBound {
                queued: self.stdout_peak_bytes,
                notional: STDOUT_CAPACITY,
                peak: self.stdout_peak_bytes,
            });
        }
        if self.stderr_bytes > STDERR_LIMIT {
            return Err(SupervisorOracleError::StderrOverBound(self.stderr_bytes));
        }
        if self.wake_takes > self.wake_signals || self.notifications != self.wake_takes {
            return Err(SupervisorOracleError::NotificationInconsistent {
                signals: self.wake_signals,
                takes: self.wake_takes,
                notifications: self.notifications,
            });
        }
        if self.stale_rejections == 0 && self.fault == SupervisorFault::StaleReply {
            return Err(SupervisorOracleError::StaleCompletionCommitted);
        }
        Ok(())
    }
}

pub(crate) enum SupervisorRuntime {
    Process(Box<SupervisorMachine>),
    Broker(Box<BrokerCleanupMachine>),
}

impl SupervisorRuntime {
    pub(crate) fn prepare(spec: SupervisorSpec) -> Result<Self, SupervisorOracleError> {
        if spec.fault.is_cleanup_broker() {
            BrokerCleanupMachine::prepare(spec).map(|machine| Self::Broker(Box::new(machine)))
        } else {
            SupervisorMachine::prepare(spec).map(|machine| Self::Process(Box::new(machine)))
        }
    }

    pub(crate) fn is_complete(&self) -> bool {
        match self {
            Self::Process(machine) => machine.is_complete(),
            Self::Broker(machine) => machine.is_complete(),
        }
    }

    pub(crate) fn next_wake_deadline_ns(&self) -> Option<u64> {
        match self {
            Self::Process(machine) => machine.next_wake_deadline_ns(),
            Self::Broker(machine) => machine.next_wake_deadline_ns(),
        }
    }

    pub(crate) fn step_one(&mut self) -> Result<bool, SupervisorOracleError> {
        match self {
            Self::Process(machine) => machine.step_one(),
            Self::Broker(machine) => machine.step_one(),
        }
    }

    pub(crate) fn finish(self) -> Result<SupervisorReport, SupervisorOracleError> {
        match self {
            Self::Process(machine) => Ok(machine.finish()),
            Self::Broker(machine) => machine.finish(),
        }
    }
}

pub fn run_supervisor_simulation(
    spec: &SupervisorSpec,
) -> Result<SupervisorReport, SupervisorOracleError> {
    let mut machine = SupervisorRuntime::prepare(spec.clone())?;
    while !machine.is_complete() {
        if !machine.step_one()? {
            break;
        }
    }
    let report = machine.finish()?;
    report.verify()?;
    Ok(report)
}

pub fn run_cleanup_broker_simulation(
    spec: &SupervisorSpec,
) -> Result<SupervisorReport, SupervisorOracleError> {
    let mut machine = BrokerCleanupMachine::prepare(spec.clone())?;
    while !machine.is_complete() {
        if !machine.step_one()? {
            break;
        }
    }
    let report = machine.finish()?;
    report.verify()?;
    Ok(report)
}

fn message_kind(message: &CommonMessage) -> &'static str {
    match message {
        CommonMessage::Devices(_) => "devices",
        CommonMessage::Ready { .. } => "ready",
        CommonMessage::Diagnostics(_) => "diagnostics",
        CommonMessage::Frame(_) => "frame",
        CommonMessage::Error { .. } => "error",
        CommonMessage::Finished { .. } => "finished",
        CommonMessage::DeviceCapabilities(_) => "device_capabilities",
        CommonMessage::ConfigurationState(_) => "configuration_state",
        CommonMessage::Command(_) => "command",
        CommonMessage::Piezo(_) => "piezo",
        CommonMessage::Lvdt(_) => "lvdt",
    }
}

fn exit_label(status: ExitStatus) -> String {
    match status {
        ExitStatus::Code(code) => format!("code:{code}"),
        ExitStatus::Signal(signal) => format!("signal:{}", signal.name()),
    }
}

fn event_name(event: SupervisorEvent) -> &'static str {
    match event {
        SupervisorEvent::Exec => "exec",
        SupervisorEvent::WorkerCrash => "worker_crash",
        SupervisorEvent::WorkerOutput => "worker_output",
        SupervisorEvent::ControlWrite => "control_write",
        SupervisorEvent::ControlDeadline => "control_deadline",
        SupervisorEvent::ChildExitNotification => "child_exit_notification",
        SupervisorEvent::CleanupGracefulDeadline => "cleanup_graceful_deadline",
        SupervisorEvent::CleanupInterruptDeadline => "cleanup_interrupt_deadline",
        SupervisorEvent::CleanupKillDeadline => "cleanup_kill_deadline",
    }
}

const BROKER_ACTOR_SCRIPT: ActorId = ActorId::new(801);
const BROKER_ACTOR_VIEWER: ActorId = ActorId::new(802);
const BROKER_ACTOR_WORKER: ActorId = ActorId::new(803);
const BROKER_ACTOR_DEADLINE: ActorId = ActorId::new(804);
const BROKER_ACTOR_BROKER: ActorId = ActorId::new(805);
const BROKER_ACTOR_STDIN: ActorId = ActorId::new(806);
const BROKER_MAX_STEPS: u32 = 2048;
const BROKER_SCRIPT_JITTER_NS: u64 = 100_000;
const BROKER_JITTER_NS: u64 = 300_000;
const BROKER_SPAWN_DELAY_NS: u64 = 1_000_000;
const BROKER_VIEWER_EXIT_DELAY_NS: u64 = 3_000_000;
const BROKER_KILL_EXIT_DELAY_NS: u64 = 1_000_000;
const BROKER_CLEANUP_EXIT_DELAY_NS: u64 = 30_000_000;
const BROKER_MS_NS: u64 = 1_000_000;

#[derive(Clone, Debug, PartialEq, Eq)]
enum BrokerScriptAction {
    Request(BrokerRequest),
    Requests(Vec<BrokerRequest>),
    RawBytes(Vec<u8>),
    ControlBytes(Vec<u8>),
    WorkerExit(ProcessExit),
    Signal(Signal),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BrokerScriptStep {
    at_ns: u64,
    action: BrokerScriptAction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BrokerSimEvent {
    Script(usize),
    BrokerReadable,
    StdinReadable,
    ViewerSpawn,
    ViewerExit(ProcessExit),
    WorkerExit(ProcessExit),
    Deadline,
}

struct BrokerScenarioPlan {
    viewer_ignores_interrupt: bool,
    worker_ignores_interrupt: bool,
    worker_exit_after_cleanup: bool,
    script: Vec<BrokerScriptStep>,
}

fn broker_ms(value: u64) -> u64 {
    value.saturating_mul(BROKER_MS_NS)
}

fn broker_step(at_ns: u64, action: BrokerScriptAction) -> BrokerScriptStep {
    BrokerScriptStep { at_ns, action }
}

fn broker_scenario(fault: SupervisorFault) -> Result<BrokerScenarioPlan, SupervisorOracleError> {
    let token = ViewerToken::from_wire;
    let start_frame = BrokerRequest::StartViewer.encode();
    let mut plan = BrokerScenarioPlan {
        viewer_ignores_interrupt: false,
        worker_ignores_interrupt: false,
        worker_exit_after_cleanup: false,
        script: Vec::new(),
    };
    match fault {
        SupervisorFault::CleanupBrokerGraceful => {
            let mut unknown = BrokerRequest::BeginCleanup.encode();
            let marker = 17_u64.to_le_bytes();
            for (slot, byte) in unknown.iter_mut().zip(marker.iter()) {
                *slot = *byte;
            }
            let first = start_frame
                .get(..7)
                .map_or_else(Vec::new, |bytes| bytes.to_vec());
            let rest = start_frame
                .get(7..)
                .map_or_else(Vec::new, |bytes| bytes.to_vec());
            plan.worker_exit_after_cleanup = true;
            plan.script = vec![
                broker_step(broker_ms(5), BrokerScriptAction::RawBytes(unknown.to_vec())),
                broker_step(broker_ms(10), BrokerScriptAction::RawBytes(first)),
                broker_step(broker_ms(11), BrokerScriptAction::RawBytes(rest)),
                broker_step(
                    broker_ms(20),
                    BrokerScriptAction::Request(BrokerRequest::StartViewer),
                ),
                broker_step(
                    broker_ms(30),
                    BrokerScriptAction::Requests(vec![
                        BrokerRequest::ViewerStatus { token: token(0) },
                        BrokerRequest::ViewerStatus { token: token(99) },
                    ]),
                ),
                broker_step(
                    broker_ms(40),
                    BrokerScriptAction::Request(BrokerRequest::ViewerStatus { token: token(1) }),
                ),
                broker_step(
                    broker_ms(50),
                    BrokerScriptAction::Request(BrokerRequest::StopViewer { token: token(1) }),
                ),
                broker_step(
                    broker_ms(70),
                    BrokerScriptAction::Request(BrokerRequest::ViewerStatus { token: token(1) }),
                ),
                broker_step(
                    broker_ms(80),
                    BrokerScriptAction::Request(BrokerRequest::StopViewer { token: token(1) }),
                ),
                broker_step(
                    broker_ms(90),
                    BrokerScriptAction::Request(BrokerRequest::StartViewer),
                ),
                broker_step(
                    broker_ms(100),
                    BrokerScriptAction::Request(BrokerRequest::StartViewer),
                ),
                broker_step(
                    broker_ms(110),
                    BrokerScriptAction::Requests(vec![
                        BrokerRequest::StopViewer { token: token(1) },
                        BrokerRequest::ViewerStatus { token: token(1) },
                    ]),
                ),
                broker_step(
                    broker_ms(120),
                    BrokerScriptAction::Request(BrokerRequest::ViewerStatus { token: token(2) }),
                ),
                broker_step(
                    broker_ms(130),
                    BrokerScriptAction::Request(BrokerRequest::StopViewer { token: token(2) }),
                ),
                broker_step(
                    broker_ms(150),
                    BrokerScriptAction::Requests(vec![
                        BrokerRequest::ViewerStatus { token: token(1) },
                        BrokerRequest::StopViewer { token: token(0) },
                    ]),
                ),
                broker_step(
                    broker_ms(170),
                    BrokerScriptAction::Request(BrokerRequest::BeginCleanup),
                ),
                broker_step(
                    broker_ms(180),
                    BrokerScriptAction::Requests(vec![
                        BrokerRequest::StartViewer,
                        BrokerRequest::BeginCleanup,
                    ]),
                ),
            ];
        }
        SupervisorFault::CleanupBrokerForced => {
            plan.viewer_ignores_interrupt = true;
            plan.worker_ignores_interrupt = true;
            plan.script = vec![
                broker_step(
                    broker_ms(10),
                    BrokerScriptAction::Request(BrokerRequest::StartViewer),
                ),
                broker_step(
                    broker_ms(20),
                    BrokerScriptAction::Requests(vec![
                        BrokerRequest::ViewerStatus { token: token(0) },
                        BrokerRequest::ViewerStatus { token: token(1) },
                    ]),
                ),
                broker_step(
                    broker_ms(30),
                    BrokerScriptAction::Request(BrokerRequest::StartViewer),
                ),
                broker_step(
                    broker_ms(40),
                    BrokerScriptAction::Requests(vec![
                        BrokerRequest::StopViewer { token: token(1) },
                        BrokerRequest::ViewerStatus { token: token(1) },
                        BrokerRequest::StartViewer,
                    ]),
                ),
                broker_step(
                    broker_ms(560),
                    BrokerScriptAction::Request(BrokerRequest::BeginCleanup),
                ),
                broker_step(
                    broker_ms(570),
                    BrokerScriptAction::Requests(vec![
                        BrokerRequest::ViewerStatus { token: token(1) },
                        BrokerRequest::StopViewer { token: token(1) },
                    ]),
                ),
                broker_step(
                    broker_ms(580),
                    BrokerScriptAction::Requests(vec![
                        BrokerRequest::StartViewer,
                        BrokerRequest::StopViewer { token: token(0) },
                    ]),
                ),
                broker_step(
                    broker_ms(620),
                    BrokerScriptAction::WorkerExit(ProcessExit::Code(0)),
                ),
            ];
        }
        SupervisorFault::CleanupBrokerWatchdog => {
            plan.viewer_ignores_interrupt = true;
            plan.worker_ignores_interrupt = true;
            plan.script = vec![
                broker_step(
                    broker_ms(10),
                    BrokerScriptAction::Request(BrokerRequest::StartViewer),
                ),
                broker_step(
                    broker_ms(30),
                    BrokerScriptAction::Request(BrokerRequest::StopViewer { token: token(1) }),
                ),
                broker_step(
                    broker_ms(40),
                    BrokerScriptAction::Request(BrokerRequest::BeginCleanup),
                ),
                broker_step(broker_ms(120), BrokerScriptAction::Signal(Signal::User1)),
            ];
        }
        SupervisorFault::CleanupBrokerControlStall => {
            plan.viewer_ignores_interrupt = true;
            plan.worker_ignores_interrupt = true;
            let mut control = Vec::new();
            control.extend_from_slice(&8_u32.to_le_bytes());
            control.extend_from_slice(&[80, 67, 65, 80, 1, 0, 0, 0]);
            plan.script = vec![
                broker_step(
                    broker_ms(5),
                    BrokerScriptAction::Request(BrokerRequest::StartViewer),
                ),
                broker_step(broker_ms(20), BrokerScriptAction::ControlBytes(control)),
                broker_step(
                    broker_ms(400),
                    BrokerScriptAction::Request(BrokerRequest::BeginCleanup),
                ),
                broker_step(
                    broker_ms(500),
                    BrokerScriptAction::Request(BrokerRequest::ViewerStatus { token: token(1) }),
                ),
                broker_step(
                    broker_ms(600),
                    BrokerScriptAction::Request(BrokerRequest::StartViewer),
                ),
            ];
        }
        SupervisorFault::CleanupBrokerRepeatedDeadline => {
            plan.viewer_ignores_interrupt = true;
            plan.worker_ignores_interrupt = true;
            plan.script = vec![
                broker_step(
                    broker_ms(10),
                    BrokerScriptAction::Request(BrokerRequest::StartViewer),
                ),
                broker_step(
                    broker_ms(20),
                    BrokerScriptAction::Request(BrokerRequest::BeginCleanup),
                ),
                broker_step(
                    broker_ms(40),
                    BrokerScriptAction::Request(BrokerRequest::BeginCleanup),
                ),
                broker_step(
                    broker_ms(3100),
                    BrokerScriptAction::Requests(vec![
                        BrokerRequest::ViewerStatus { token: token(1) },
                        BrokerRequest::StopViewer { token: token(1) },
                        BrokerRequest::BeginCleanup,
                    ]),
                ),
                broker_step(
                    broker_ms(3110),
                    BrokerScriptAction::Requests(vec![
                        BrokerRequest::StopViewer { token: token(0) },
                        BrokerRequest::ViewerStatus { token: token(0) },
                    ]),
                ),
            ];
        }
        _ => {
            return Err(SupervisorOracleError::UnexpectedBrokerFault { fault });
        }
    }
    plan.script.sort_by_key(|step| step.at_ns);
    Ok(plan)
}

fn broker_error(error: BrokerOwnerError) -> SupervisorOracleError {
    SupervisorOracleError::BrokerOwner(error)
}

pub(crate) struct BrokerCleanupMachine {
    spec: SupervisorSpec,
    rng: DetRng,
    kernel: SimKernel<BrokerSimEvent>,
    core: BrokerOwner,
    frame_reader: BrokerFrameReader,
    broker_inbox: VecDeque<u8>,
    broker_readable_scheduled: bool,
    stdin_inbox: VecDeque<u8>,
    stdin_readable_scheduled: bool,
    script: Vec<BrokerScriptStep>,
    viewer_ignores_interrupt: bool,
    worker_ignores_interrupt: bool,
    worker_exit_after_cleanup: bool,
    worker_cleanup_exit_scheduled: bool,
    viewer_os_present: bool,
    viewer_spawn_count: u32,
    worker_exit_wake: Option<WakeId>,
    viewer_exit_wake: Option<WakeId>,
    deadline_wake: Option<(u64, WakeId)>,
    scheduled_wakes: Vec<WakeId>,
    trace: Vec<String>,
    cleanup_effects: Vec<String>,
    escalations: u32,
    protocol_failures: u64,
    completion: Option<BrokerCompletion>,
    completed_at_ns: Option<u64>,
    worker_reaped: bool,
    viewer_reaped_count: usize,
    cleanup_stages: Vec<CleanupStage>,
    steps: u32,
    complete: bool,
}

impl BrokerCleanupMachine {
    fn prepare(spec: SupervisorSpec) -> Result<Self, SupervisorOracleError> {
        let clock = SimClock::new(SimTime::ZERO);
        let mut kernel = SimKernel::new(clock, 64).map_err(SupervisorOracleError::KernelInit)?;
        let mut rng =
            RngStream::new(spec.seed, RngDomain::Supervisor, ActorId::new(901), 0).generator();
        let plan = broker_scenario(spec.fault)?;
        let viewer_ignores_interrupt = plan.viewer_ignores_interrupt;
        let worker_ignores_interrupt = plan.worker_ignores_interrupt;
        let worker_exit_after_cleanup = plan.worker_exit_after_cleanup;
        let script = plan.script;
        let mut scheduled_wakes = Vec::new();
        for (index, step) in script.iter().enumerate() {
            let jitter = rng.below(BROKER_SCRIPT_JITTER_NS + 1);
            let deadline = step.at_ns.saturating_add(jitter);
            let wake_id = kernel
                .schedule(
                    BROKER_ACTOR_SCRIPT,
                    WakeAt::new(SimTime::from_nanoseconds(deadline)),
                    BrokerSimEvent::Script(index),
                )
                .map_err(SupervisorOracleError::BrokerKernel)?;
            scheduled_wakes.push(wake_id);
        }
        let mut machine = Self {
            spec,
            rng,
            kernel,
            core: BrokerOwner::new(PRODUCTION_BROKER_POLICY),
            frame_reader: BrokerFrameReader::new(),
            broker_inbox: VecDeque::new(),
            broker_readable_scheduled: false,
            stdin_inbox: VecDeque::new(),
            stdin_readable_scheduled: false,
            script,
            viewer_ignores_interrupt,
            worker_ignores_interrupt,
            worker_exit_after_cleanup,
            worker_cleanup_exit_scheduled: false,
            viewer_os_present: false,
            viewer_spawn_count: 0,
            worker_exit_wake: None,
            viewer_exit_wake: None,
            deadline_wake: None,
            scheduled_wakes,
            trace: Vec::new(),
            cleanup_effects: Vec::new(),
            escalations: 0,
            protocol_failures: 0,
            completion: None,
            completed_at_ns: None,
            worker_reaped: false,
            viewer_reaped_count: 0,
            cleanup_stages: vec![CleanupStage::Idle],
            steps: 0,
            complete: false,
        };
        machine.trace(
            "spec",
            format!(
                "{}:{}",
                machine.spec.seed.value(),
                machine.spec.fault.name()
            ),
        );
        machine.refresh_deadline()?;
        Ok(machine)
    }

    fn record_cleanup_stage(&mut self) {
        let stage = match self.completion {
            Some(completion) if completion.forced => CleanupStage::TimedOut,
            Some(_) => CleanupStage::Complete,
            None => match self.core.phase() {
                CleanupPhase::Running => CleanupStage::Idle,
                CleanupPhase::Stopping { .. } => CleanupStage::Reaping,
                CleanupPhase::Failed { .. } => CleanupStage::TimedOut,
            },
        };
        if self.cleanup_stages.last() != Some(&stage) {
            self.cleanup_stages.push(stage);
        }
    }

    fn reaped_count(&self) -> usize {
        let worker: usize = if self.worker_reaped { 1 } else { 0 };
        worker.saturating_add(self.viewer_reaped_count)
    }

    fn now_ns(&self) -> u64 {
        self.kernel.now().nanoseconds()
    }

    fn trace(&mut self, kind: &str, detail: impl AsRef<str>) {
        if self.trace.len() >= TRACE_LIMIT {
            return;
        }
        self.trace
            .push(format!("{}|{}|{}", self.now_ns(), kind, detail.as_ref()));
    }

    fn jitter_delay(&mut self, base_ns: u64) -> u64 {
        base_ns.saturating_add(self.rng.below(BROKER_JITTER_NS + 1))
    }

    fn schedule_at(
        &mut self,
        actor: ActorId,
        deadline_ns: u64,
        event: BrokerSimEvent,
    ) -> Result<WakeId, SupervisorOracleError> {
        let deadline = deadline_ns.max(self.now_ns());
        let wake_id = self
            .kernel
            .schedule(
                actor,
                WakeAt::new(SimTime::from_nanoseconds(deadline)),
                event,
            )
            .map_err(SupervisorOracleError::BrokerKernel)?;
        self.scheduled_wakes.push(wake_id);
        Ok(wake_id)
    }

    fn refresh_deadline(&mut self) -> Result<(), SupervisorOracleError> {
        let next = self.core.next_deadline_ns();
        if let Some((deadline, wake_id)) = self.deadline_wake {
            if Some(deadline) == next {
                return Ok(());
            }
            let _ = self.kernel.cancel(wake_id);
            self.deadline_wake = None;
        }
        if let Some(deadline) = next {
            let wake_id =
                self.schedule_at(BROKER_ACTOR_DEADLINE, deadline, BrokerSimEvent::Deadline)?;
            self.deadline_wake = Some((deadline, wake_id));
        }
        Ok(())
    }

    fn mark_complete(&mut self) {
        if self.completed_at_ns.is_none() {
            self.completed_at_ns = Some(self.now_ns());
        }
        self.complete = true;
        for wake_id in self.scheduled_wakes.drain(..) {
            let _ = self.kernel.cancel(wake_id);
        }
        self.deadline_wake = None;
        self.worker_exit_wake = None;
        self.viewer_exit_wake = None;
    }

    fn after_transition(&mut self) -> Result<(), SupervisorOracleError> {
        if let Some(completion) = self.core.completion() {
            if self.completion.is_none() {
                self.trace(
                    "completion",
                    format!(
                        "exit={}:worker_status={}:forced={}",
                        completion.exit.name(),
                        completion.worker_status,
                        completion.forced
                    ),
                );
                self.completion = Some(completion);
            }
            self.record_cleanup_stage();
            self.mark_complete();
            return Ok(());
        }
        self.refresh_deadline()
    }

    fn schedule_broker_readable(&mut self) -> Result<(), SupervisorOracleError> {
        if self.broker_readable_scheduled
            || self.broker_inbox.is_empty()
            || self.core.broker_closed()
        {
            return Ok(());
        }
        let now_ns = self.now_ns();
        self.schedule_at(BROKER_ACTOR_BROKER, now_ns, BrokerSimEvent::BrokerReadable)?;
        self.broker_readable_scheduled = true;
        Ok(())
    }

    fn schedule_stdin_readable(&mut self) -> Result<(), SupervisorOracleError> {
        if self.stdin_readable_scheduled
            || self.stdin_inbox.is_empty()
            || self.core.stdin_closed()
            || self.core.has_pending_control()
        {
            return Ok(());
        }
        let now_ns = self.now_ns();
        self.schedule_at(BROKER_ACTOR_STDIN, now_ns, BrokerSimEvent::StdinReadable)?;
        self.stdin_readable_scheduled = true;
        Ok(())
    }

    fn schedule_viewer_exit(
        &mut self,
        status: ProcessExit,
        delay_ns: u64,
    ) -> Result<(), SupervisorOracleError> {
        if let Some(previous) = self.viewer_exit_wake.take() {
            let _ = self.kernel.cancel(previous);
        }
        let deadline = self.now_ns().saturating_add(delay_ns);
        let wake_id = self.schedule_at(
            BROKER_ACTOR_VIEWER,
            deadline,
            BrokerSimEvent::ViewerExit(status),
        )?;
        self.viewer_exit_wake = Some(wake_id);
        Ok(())
    }

    fn schedule_worker_exit(
        &mut self,
        status: ProcessExit,
        delay_ns: u64,
    ) -> Result<(), SupervisorOracleError> {
        if let Some(previous) = self.worker_exit_wake.take() {
            let _ = self.kernel.cancel(previous);
        }
        let deadline = self.now_ns().saturating_add(delay_ns);
        let wake_id = self.schedule_at(
            BROKER_ACTOR_WORKER,
            deadline,
            BrokerSimEvent::WorkerExit(status),
        )?;
        self.worker_exit_wake = Some(wake_id);
        Ok(())
    }

    fn apply_core(
        &mut self,
        event: BrokerOwnerEvent<'_>,
        now_ns: u64,
    ) -> Result<(), SupervisorOracleError> {
        let effects = self
            .core
            .apply(event, now_ns, |_| false)
            .map_err(broker_error)?;
        self.record_cleanup_stage();
        self.apply_effects(effects)
    }

    fn apply_effects(
        &mut self,
        effects: Vec<BrokerOwnerEffect>,
    ) -> Result<(), SupervisorOracleError> {
        for effect in effects {
            self.apply_effect(effect)?;
        }
        Ok(())
    }

    fn apply_effect(&mut self, effect: BrokerOwnerEffect) -> Result<(), SupervisorOracleError> {
        match effect {
            BrokerOwnerEffect::Reply(reply) => {
                let bytes = reply.encode();
                let codec_valid = match reply {
                    BrokerReply::BeginCleanup(inner) => BeginCleanupReply::decode(&bytes) == inner,
                    BrokerReply::StartViewer(inner) => {
                        matches!(StartViewerReply::decode(&bytes), Ok(decoded) if decoded == inner)
                    }
                    BrokerReply::ViewerStatus(inner) => ViewerStatusReply::decode(&bytes) == inner,
                    BrokerReply::StopViewer(inner) => StopViewerReply::decode(&bytes) == inner,
                };
                if !codec_valid {
                    return Err(SupervisorOracleError::BrokerReplyCodecMismatch { reply });
                }
                let description = reply.describe();
                self.trace("reply", description.clone());
                self.cleanup_effects.push(format!("reply:{description}"));
                if matches!(
                    reply,
                    BrokerReply::BeginCleanup(BeginCleanupReply::Accepted)
                ) && self.worker_exit_after_cleanup
                    && !self.worker_cleanup_exit_scheduled
                {
                    self.worker_cleanup_exit_scheduled = true;
                    let delay = self.jitter_delay(BROKER_CLEANUP_EXIT_DELAY_NS);
                    self.schedule_worker_exit(ProcessExit::Code(0), delay)?;
                }
            }
            BrokerOwnerEffect::Diagnostic(diagnostic) => {
                let message = diagnostic.to_string();
                self.trace("diagnostic", message.clone());
                self.cleanup_effects.push(format!("diagnostic:{message}"));
                if matches!(diagnostic, BrokerDiagnostic::ViewerReaped { .. }) {
                    self.viewer_reaped_count = self.viewer_reaped_count.saturating_add(1);
                }
                if matches!(diagnostic, BrokerDiagnostic::UnknownOperation(_)) {
                    self.protocol_failures = self.protocol_failures.saturating_add(1);
                }
            }
            BrokerOwnerEffect::SpawnViewer => {
                self.trace("spawn_viewer", "requested");
                self.cleanup_effects.push("spawn_viewer".to_owned());
                let delay = self.jitter_delay(BROKER_SPAWN_DELAY_NS);
                let deadline = self.now_ns().saturating_add(delay);
                self.schedule_at(BROKER_ACTOR_VIEWER, deadline, BrokerSimEvent::ViewerSpawn)?;
            }
            BrokerOwnerEffect::SignalViewer(signal) => {
                let name = signal.name();
                self.trace("signal_viewer", name);
                self.cleanup_effects.push(format!("signal_viewer:{name}"));
                if signal == Signal::Interrupt && self.viewer_ignores_interrupt {
                    self.trace("viewer_interrupt_ignored", "");
                } else if self.viewer_os_present && self.viewer_exit_wake.is_none() {
                    let delay = self.jitter_delay(BROKER_VIEWER_EXIT_DELAY_NS);
                    self.schedule_viewer_exit(ProcessExit::Signal(signal.number()), delay)?;
                }
            }
            BrokerOwnerEffect::KillViewer => {
                self.trace("kill_viewer", "");
                self.cleanup_effects.push("kill_viewer".to_owned());
                self.escalations = self.escalations.saturating_add(1);
                if self.viewer_os_present {
                    let delay = self.jitter_delay(BROKER_KILL_EXIT_DELAY_NS);
                    self.schedule_viewer_exit(ProcessExit::Signal(9), delay)?;
                }
            }
            BrokerOwnerEffect::SignalWorker(signal) => {
                let name = signal.name();
                self.trace("signal_worker", name);
                self.cleanup_effects.push(format!("signal_worker:{name}"));
                if signal == Signal::Interrupt && self.worker_ignores_interrupt {
                    self.trace("worker_interrupt_ignored", "");
                } else if self.worker_exit_wake.is_none() && !self.core.worker_is_exited() {
                    let delay = self.jitter_delay(BROKER_VIEWER_EXIT_DELAY_NS);
                    self.schedule_worker_exit(ProcessExit::Code(0), delay)?;
                }
            }
            BrokerOwnerEffect::KillWorker => {
                self.trace("kill_worker", "");
                self.cleanup_effects.push("kill_worker".to_owned());
                self.escalations = self.escalations.saturating_add(1);
                if !self.core.worker_is_exited() {
                    let delay = self.jitter_delay(BROKER_KILL_EXIT_DELAY_NS);
                    self.schedule_worker_exit(ProcessExit::Signal(9), delay)?;
                }
            }
        }
        Ok(())
    }

    fn enqueue_broker_bytes(&mut self, bytes: &[u8]) -> Result<(), SupervisorOracleError> {
        self.broker_inbox.extend(bytes.iter().copied());
        self.schedule_broker_readable()
    }

    fn handle_script(&mut self, index: usize) -> Result<(), SupervisorOracleError> {
        let Some(step) = self.script.get(index).cloned() else {
            return Err(SupervisorOracleError::MissingBrokerScriptStep { index });
        };
        match step.action {
            BrokerScriptAction::Request(request) => {
                self.trace("request", format!("{request:?}"));
                let bytes = request.encode();
                self.enqueue_broker_bytes(&bytes)?;
            }
            BrokerScriptAction::Requests(requests) => {
                let mut bytes = Vec::new();
                for request in &requests {
                    self.trace("request", format!("{request:?}"));
                    bytes.extend_from_slice(&request.encode());
                }
                self.enqueue_broker_bytes(&bytes)?;
            }
            BrokerScriptAction::RawBytes(bytes) => {
                self.trace("raw_bytes", format!("{}bytes", bytes.len()));
                self.enqueue_broker_bytes(&bytes)?;
            }
            BrokerScriptAction::ControlBytes(bytes) => {
                self.trace("control_enqueue", format!("{}bytes", bytes.len()));
                self.stdin_inbox.extend(bytes);
                self.schedule_stdin_readable()?;
            }
            BrokerScriptAction::WorkerExit(status) => {
                if !self.core.worker_is_exited() && self.worker_exit_wake.is_none() {
                    let now_ns = self.now_ns();
                    let wake_id = self.schedule_at(
                        BROKER_ACTOR_WORKER,
                        now_ns,
                        BrokerSimEvent::WorkerExit(status),
                    )?;
                    self.worker_exit_wake = Some(wake_id);
                }
            }
            BrokerScriptAction::Signal(signal) => {
                self.trace("signal", signal.name());
                let now_ns = self.now_ns();
                self.apply_core(BrokerOwnerEvent::Signal(signal), now_ns)?;
            }
        }
        Ok(())
    }

    fn handle_broker_readable(&mut self) -> Result<(), SupervisorOracleError> {
        self.broker_readable_scheduled = false;
        if self.broker_inbox.is_empty() {
            return Ok(());
        }
        let capacity = self.frame_reader.remaining_capacity();
        if capacity == 0 {
            return Ok(());
        }
        let take = capacity.min(self.broker_inbox.len());
        let bytes: Vec<u8> = self.broker_inbox.drain(..take).collect();
        self.trace(
            "broker_read",
            format!("{}bytes:{}", bytes.len(), encode_hex(&bytes)),
        );
        if let Some(frame) = self.frame_reader.push(&bytes) {
            self.trace("broker_frame", encode_hex(&frame));
            self.handle_broker_frame(frame)?;
        }
        if !self.broker_inbox.is_empty() {
            self.schedule_broker_readable()?;
        }
        Ok(())
    }

    fn handle_broker_frame(
        &mut self,
        frame: [u8; supervisor_core::BROKER_REQUEST_BYTES],
    ) -> Result<(), SupervisorOracleError> {
        let now_ns = self.now_ns();
        self.apply_core(BrokerOwnerEvent::BrokerFrame(frame), now_ns)
    }

    fn handle_stdin_readable(&mut self) -> Result<(), SupervisorOracleError> {
        self.stdin_readable_scheduled = false;
        let Some(plan) = self.core.control_read_plan().map_err(broker_error)? else {
            return Ok(());
        };
        let take = plan.max_bytes.min(self.stdin_inbox.len());
        if take == 0 {
            return Ok(());
        }
        let bytes: Vec<u8> = self.stdin_inbox.drain(..take).collect();
        self.trace("stdin_read", format!("{}bytes", bytes.len()));
        let now_ns = self.now_ns();
        self.apply_core(
            BrokerOwnerEvent::ControlBytes {
                bytes: &bytes,
                plan,
            },
            now_ns,
        )?;
        if !self.stdin_inbox.is_empty() {
            self.schedule_stdin_readable()?;
        }
        Ok(())
    }

    fn handle_viewer_spawn(&mut self) -> Result<(), SupervisorOracleError> {
        let now_ns = self.now_ns();
        let seed_offset = u16::try_from(self.spec.seed.value() % 1000).unwrap_or(0);
        let spawn_index = u16::try_from(self.viewer_spawn_count).unwrap_or(0);
        let port = 40_000_u16
            .wrapping_add(seed_offset)
            .wrapping_add(spawn_index);
        let pid = Pid(300_u32.saturating_add(self.viewer_spawn_count));
        self.trace("viewer_spawn", format!("pid={pid}:port={port}"));
        let effects = self
            .core
            .apply(
                BrokerOwnerEvent::ViewerSpawned { pid, port },
                now_ns,
                |_| false,
            )
            .map_err(broker_error)?;
        self.record_cleanup_stage();
        self.viewer_os_present = true;
        self.viewer_spawn_count = self.viewer_spawn_count.saturating_add(1);
        self.apply_effects(effects)
    }

    fn handle_viewer_exit(&mut self, status: ProcessExit) -> Result<(), SupervisorOracleError> {
        if self.core.viewer_is_exited() {
            return Ok(());
        }
        let now_ns = self.now_ns();
        self.trace("viewer_exit", status.to_string());
        let effects = self
            .core
            .apply(
                BrokerOwnerEvent::Reap {
                    worker_exit: None,
                    viewer_exit: Some(status),
                },
                now_ns,
                |_| false,
            )
            .map_err(broker_error)?;
        self.record_cleanup_stage();
        self.apply_effects(effects)
    }

    fn handle_worker_exit(&mut self, status: ProcessExit) -> Result<(), SupervisorOracleError> {
        if self.core.worker_is_exited() {
            return Ok(());
        }
        let now_ns = self.now_ns();
        self.trace("worker_exit", status.to_string());
        let effects = self
            .core
            .apply(
                BrokerOwnerEvent::Reap {
                    worker_exit: Some(status),
                    viewer_exit: None,
                },
                now_ns,
                |_| false,
            )
            .map_err(broker_error)?;
        if self.core.worker_is_exited() {
            self.worker_reaped = true;
        }
        self.record_cleanup_stage();
        self.apply_effects(effects)
    }

    fn handle_deadline(&mut self) -> Result<(), SupervisorOracleError> {
        let now_ns = self.now_ns();
        self.trace("deadline", "tick");
        self.apply_core(BrokerOwnerEvent::Deadlines, now_ns)
    }

    fn next_wake_deadline_ns(&self) -> Option<u64> {
        self.kernel
            .next_deadline()
            .map(|deadline| deadline.nanoseconds())
    }

    fn is_complete(&self) -> bool {
        self.complete
    }

    fn step_one(&mut self) -> Result<bool, SupervisorOracleError> {
        if self.complete {
            return Ok(false);
        }
        let wake = match self.kernel.pop_next() {
            Ok(Some(wake)) => wake,
            Ok(None) => return Ok(false),
            Err(error) => return Err(SupervisorOracleError::BrokerKernel(error)),
        };
        self.steps = self.steps.saturating_add(1);
        if self.steps > BROKER_MAX_STEPS {
            self.trace("step_limit", "exceeded");
            return Ok(false);
        }
        let wake_id = wake.id();
        let event = *wake.payload();
        self.trace("event", broker_event_name(event));
        match event {
            BrokerSimEvent::Script(index) => self.handle_script(index)?,
            BrokerSimEvent::BrokerReadable => self.handle_broker_readable()?,
            BrokerSimEvent::StdinReadable => self.handle_stdin_readable()?,
            BrokerSimEvent::ViewerSpawn => self.handle_viewer_spawn()?,
            BrokerSimEvent::ViewerExit(status) => {
                if self.viewer_exit_wake == Some(wake_id) {
                    self.viewer_exit_wake = None;
                }
                self.handle_viewer_exit(status)?;
            }
            BrokerSimEvent::WorkerExit(status) => {
                if self.worker_exit_wake == Some(wake_id) {
                    self.worker_exit_wake = None;
                }
                self.handle_worker_exit(status)?;
            }
            BrokerSimEvent::Deadline => {
                if self
                    .deadline_wake
                    .is_some_and(|(_, scheduled)| scheduled == wake_id)
                {
                    self.deadline_wake = None;
                }
                self.handle_deadline()?;
            }
        }
        if !self.complete {
            self.after_transition()?;
        }
        Ok(true)
    }

    fn finish(mut self) -> Result<SupervisorReport, SupervisorOracleError> {
        self.record_cleanup_stage();
        let Some(completion) = self.completion else {
            return Err(SupervisorOracleError::MissingBrokerCompletion {
                phase: self.core.phase(),
                reaped: self.reaped_count(),
                stages: self.cleanup_stages,
            });
        };
        let outcome = match completion.exit {
            BrokerExit::Success => SupervisorOutcome::Completed,
            BrokerExit::Failure => SupervisorOutcome::ControlFailed,
            BrokerExit::Forced => SupervisorOutcome::Escalated,
        };
        let trace_bytes = self.trace.join("\n").into_bytes();
        let trace_hash = hash_hex(&trace_bytes);
        let mut output = Vec::new();
        output.extend_from_slice(outcome.name().as_bytes());
        output.push(b'\n');
        output.extend_from_slice(&trace_bytes);
        let output_hash = hash_hex(&output);
        let process_reaped = self.reaped_count();
        let virtual_time_ns = self.completed_at_ns.unwrap_or_else(|| self.now_ns());
        let cleanup_stages = self.cleanup_stages;
        Ok(SupervisorReport {
            seed: self.spec.seed,
            fault: self.spec.fault,
            outcome,
            trace: self.trace,
            trace_hash,
            output_hash,
            commands: Vec::new(),
            cleanup_stages,
            cleanup_effects: self.cleanup_effects,
            cleanup_escalations: self.escalations,
            virtual_time_ns,
            steps: self.steps,
            protocol_failures: self.protocol_failures,
            stale_rejections: 0,
            duplicate_rejections: 0,
            wake_signals: 0,
            wake_takes: 0,
            notifications: 0,
            stdout_peak_bytes: 0,
            stdout_rejected_bytes: 0,
            stderr_bytes: 0,
            stderr_dropped: 0,
            process_reaped,
            poisoned: false,
            slow_consumer_latched: false,
            session_errors: Vec::new(),
        })
    }
}

fn broker_event_name(event: BrokerSimEvent) -> &'static str {
    match event {
        BrokerSimEvent::Script(_) => "script",
        BrokerSimEvent::BrokerReadable => "broker_readable",
        BrokerSimEvent::StdinReadable => "stdin_readable",
        BrokerSimEvent::ViewerSpawn => "viewer_spawn",
        BrokerSimEvent::ViewerExit(_) => "viewer_exit",
        BrokerSimEvent::WorkerExit(_) => "worker_exit",
        BrokerSimEvent::Deadline => "deadline",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use supervisor_core::{CleanupError, ControlPipeCore, FramingFault, WriteProgress};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn expect_err<T, E>(result: Result<T, E>, context: &str) -> Result<E, String> {
        match result {
            Ok(_) => Err(format!("expected {context}")),
            Err(error) => Ok(error),
        }
    }

    #[test]
    fn fault_matrix_is_deterministic_and_invariant_clean() -> TestResult {
        for fault in SupervisorFault::ALL {
            for seed in 1..=4 {
                let spec = SupervisorSpec::new(seed, fault);
                let first = run_supervisor_simulation(&spec)?;
                let second = run_supervisor_simulation(&spec)?;
                assert_eq!(first.trace_hash, second.trace_hash, "{fault:?} seed {seed}");
                assert_eq!(
                    first.output_hash, second.output_hash,
                    "{fault:?} seed {seed}"
                );
                assert_eq!(first.trace, second.trace);
                assert_eq!(first.commands, second.commands);
                assert!(first.trace.len() <= TRACE_LIMIT);
                assert!(
                    first
                        .commands
                        .iter()
                        .all(|command| command.result.is_some())
                );
                assert_eq!(first.notifications, first.wake_takes);
                if !first.poisoned {
                    assert!(matches!(
                        first.cleanup_stages.last(),
                        Some(CleanupStage::Complete) | Some(CleanupStage::TimedOut)
                    ));
                }
                assert!(first.steps > 0);
            }
        }
        Ok(())
    }

    #[test]
    fn seeded_schedule_state_and_stepping_are_deterministic() -> TestResult {
        let first = run_supervisor_simulation(&SupervisorSpec::new(1, SupervisorFault::Baseline))?;
        let second = run_supervisor_simulation(&SupervisorSpec::new(2, SupervisorFault::Baseline))?;
        assert_eq!(first.outcome, SupervisorOutcome::Completed);
        assert_eq!(second.outcome, SupervisorOutcome::Completed);
        assert_ne!(first.commands, second.commands);
        let mut seen = std::collections::BTreeSet::new();
        for seed in 1..=8 {
            let report =
                run_supervisor_simulation(&SupervisorSpec::new(seed, SupervisorFault::Baseline))?;
            let command_order = report
                .commands
                .iter()
                .map(|command| command.kind.label())
                .collect::<Vec<_>>()
                .join(",");
            seen.insert((report.virtual_time_ns, report.steps, command_order));
        }
        assert!(seen.len() > 1);

        let spec = SupervisorSpec::new(7, SupervisorFault::StaleReply);
        let mut machine = SupervisorMachine::prepare(spec)?;
        let mut stepped = 0_u32;
        while !machine.is_complete() {
            assert!(machine.next_wake_deadline_ns().is_some());
            if !machine.step_one()? {
                break;
            }
            stepped = stepped.saturating_add(1);
        }
        let report = machine.finish();
        report.verify()?;
        assert_eq!(report.steps, stepped);
        Ok(())
    }

    #[test]
    fn seeded_runs_replay_exact_trace_and_output() -> TestResult {
        let spec = SupervisorSpec::new(77, SupervisorFault::StaleReply);
        let first = run_supervisor_simulation(&spec)?;
        let replay = run_supervisor_simulation(&spec)?;
        assert_eq!(first.trace_hash, replay.trace_hash);
        assert_eq!(first.output_hash, replay.output_hash);
        assert_eq!(first.stale_rejections, 1);
        assert_eq!(first.duplicate_rejections, 1);
        assert_eq!(first.outcome, SupervisorOutcome::Completed);
        assert!(first.cleanup_escalations == 0);
        Ok(())
    }

    #[test]
    fn crash_signal_and_hang_end_in_typed_outcomes() -> TestResult {
        let crash =
            run_supervisor_simulation(&SupervisorSpec::new(1, SupervisorFault::ChildCrash))?;
        assert_eq!(crash.outcome, SupervisorOutcome::Crashed);
        assert_eq!(crash.cleanup_escalations, 0);
        let signal =
            run_supervisor_simulation(&SupervisorSpec::new(1, SupervisorFault::ChildSignal))?;
        assert_eq!(signal.outcome, SupervisorOutcome::Signaled);
        let hang = run_supervisor_simulation(&SupervisorSpec::new(1, SupervisorFault::ChildHang))?;
        assert_eq!(hang.outcome, SupervisorOutcome::Escalated);
        assert_eq!(hang.cleanup_escalations, 1);
        assert!(hang.virtual_time_ns >= DEFAULT_GRACEFUL_NS);
        let escalation =
            run_supervisor_simulation(&SupervisorSpec::new(1, SupervisorFault::CleanupEscalation))?;
        assert_eq!(escalation.outcome, SupervisorOutcome::Escalated);
        assert_eq!(escalation.cleanup_escalations, 2);
        assert!(escalation.virtual_time_ns >= DEFAULT_GRACEFUL_NS + DEFAULT_INTERRUPT_NS);
        assert_eq!(
            escalation
                .cleanup_effects
                .iter()
                .filter(|effect| effect.starts_with("signal_group"))
                .count(),
            2
        );
        Ok(())
    }

    #[test]
    fn grandchild_is_reaped_and_protocol_faults_surface() -> TestResult {
        let grandchild =
            run_supervisor_simulation(&SupervisorSpec::new(3, SupervisorFault::GrandchildLeak))?;
        assert_eq!(grandchild.outcome, SupervisorOutcome::Completed);
        assert!(grandchild.process_reaped >= 2);
        assert!(
            grandchild
                .trace
                .iter()
                .any(|entry| entry.contains("lingering_group_signal"))
        );
        for fault in [
            SupervisorFault::TruncatedFrame,
            SupervisorFault::OversizedFrame,
            SupervisorFault::MalformedFrame,
        ] {
            let report = run_supervisor_simulation(&SupervisorSpec::new(9, fault))?;
            assert_eq!(
                report.outcome,
                SupervisorOutcome::ProtocolFailed,
                "{fault:?}"
            );
            assert!(report.protocol_failures > 0, "{fault:?}");
            assert!(
                report
                    .commands
                    .iter()
                    .all(|command| command.result.is_some())
            );
        }
        Ok(())
    }

    #[test]
    fn control_and_poison_faults_are_typed() -> TestResult {
        let stalled =
            run_supervisor_simulation(&SupervisorSpec::new(4, SupervisorFault::StalledControl))?;
        assert_eq!(stalled.outcome, SupervisorOutcome::ControlFailed);
        assert!(
            stalled
                .trace
                .iter()
                .any(|entry| entry.contains("control_timeout"))
        );
        let broken =
            run_supervisor_simulation(&SupervisorSpec::new(4, SupervisorFault::BrokenPipe))?;
        assert_eq!(broken.outcome, SupervisorOutcome::ControlFailed);
        assert!(
            broken
                .commands
                .iter()
                .any(|command| matches!(command.result, Some(Err(ControlWriteFault::BrokenPipe))))
        );
        let poisoned =
            run_supervisor_simulation(&SupervisorSpec::new(4, SupervisorFault::PoisonedLock))?;
        assert_eq!(poisoned.outcome, SupervisorOutcome::Quarantined);
        assert!(poisoned.poisoned);
        let slow =
            run_supervisor_simulation(&SupervisorSpec::new(4, SupervisorFault::SlowConsumer))?;
        assert!(slow.stdout_rejected_bytes > 0);
        assert!(slow.stdout_peak_bytes <= STDOUT_CAPACITY);
        Ok(())
    }

    #[test]
    fn framing_handles_partial_multiple_and_faults() -> TestResult {
        let ready = capture_protocol_core::encode_session_ready(Source::Synthetic, None, 0)?;
        let finished = capture_protocol_core::encode_session_finished(3, 0.25, None)?;
        let mut decoder =
            FrameDecoder::new(capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES, 65536);
        let mut combined = ready.clone();
        combined.extend_from_slice(&finished);
        let mut messages = Vec::new();
        let prefix = combined.get(..2).ok_or("combined prefix")?;
        decoder.feed(prefix, &mut messages)?;
        assert!(messages.is_empty());
        let middle_end = ready.len().checked_add(3).ok_or("middle boundary")?;
        let middle = combined.get(2..middle_end).ok_or("combined middle")?;
        decoder.feed(middle, &mut messages)?;
        assert_eq!(messages.len(), 1);
        assert!(matches!(
            messages.first().ok_or("first message")?,
            CommonMessage::Ready { .. }
        ));
        let suffix = combined.get(middle_end..).ok_or("combined suffix")?;
        decoder.feed(suffix, &mut messages)?;
        assert_eq!(messages.len(), 2);
        assert!(matches!(
            messages.get(1).ok_or("second message")?,
            CommonMessage::Finished { .. }
        ));
        assert_eq!(decoder.decoded_frames(), 2);
        decoder.finish()?;

        let mut truncated =
            FrameDecoder::new(capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES, 65536);
        truncated.feed(&[1, 0, 0], &mut messages)?;
        assert_eq!(
            truncated.finish(),
            Err(FramingFault::Trail { remaining: 3 })
        );

        let mut oversized =
            FrameDecoder::new(capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES, 65536);
        let fault = expect_err(
            oversized.feed(&[0xff, 0xff, 0xff, 0xff], &mut messages),
            "oversized frame",
        )?;
        assert!(matches!(
            fault,
            FramingFault::Protocol(capture_protocol_core::ProtocolError::TooLarge)
        ));

        let mut malformed =
            FrameDecoder::new(capture_protocol_core::MAX_ENVELOPE_PACKET_BYTES, 65536);
        let mut packet = vec![8, 0, 0, 0];
        packet.extend_from_slice(&[0u8; 8]);
        let fault = expect_err(malformed.feed(&packet, &mut messages), "malformed frame")?;
        assert!(matches!(
            fault,
            FramingFault::Protocol(capture_protocol_core::ProtocolError::InvalidIdentifier)
        ));
        Ok(())
    }

    #[test]
    fn control_pipe_partial_write_and_timeout_close_stream() -> TestResult {
        let mut pipe = ControlPipeCore::new(100, 64, 64);
        pipe.enqueue(b"abcdefghij", 10)?;
        assert_eq!(pipe.deadline_ns(), Some(110));
        assert_eq!(
            pipe.poll_write(4, 10),
            Ok(WriteProgress::Partial {
                written: 4,
                remaining: 6
            })
        );
        assert_eq!(
            pipe.poll_write(0, 20),
            Ok(WriteProgress::WouldBlock { remaining: 6 })
        );
        assert_eq!(
            pipe.poll_write(6, 30),
            Ok(WriteProgress::Complete { written: 6 })
        );
        assert_eq!(pipe.total_written(), 10);
        assert_eq!(pipe.completed_packets(), 1);
        assert_eq!(
            pipe.enqueue(&[0u8; 65], 40),
            Err(ControlWriteFault::Oversized {
                bytes: 65,
                limit: 64
            })
        );

        pipe.enqueue(b"stalled", 50)?;
        assert_eq!(
            pipe.poll_write(0, 149),
            Ok(WriteProgress::WouldBlock { remaining: 7 })
        );
        assert_eq!(pipe.poll_write(0, 150), Err(ControlWriteFault::TimedOut));
        assert!(pipe.is_closed());
        assert_eq!(pipe.enqueue(b"x", 160), Err(ControlWriteFault::Closed));

        let mut broken = ControlPipeCore::new(100, 64, 64);
        broken.peer_closed();
        assert_eq!(broken.enqueue(b"x", 0), Err(ControlWriteFault::BrokenPipe));
        Ok(())
    }

    #[test]
    fn cleanup_deadlines_escalate_in_order() {
        let policy = CleanupPolicy::new(10, 20, 30);
        let mut owner = CleanupOwner::new(policy);
        assert_eq!(
            owner.apply(CleanupEvent::Request { now_ns: 5 }, 5),
            Ok(CleanupEffect::SendShutdown)
        );
        assert_eq!(owner.stage(), CleanupStage::Graceful { deadline_ns: 15 });
        assert!(matches!(
            owner.apply(CleanupEvent::GracefulDeadline { now_ns: 14 }, 14),
            Err(CleanupError::DeadlineNotReached { .. })
        ));
        assert_eq!(
            owner.apply(CleanupEvent::GracefulDeadline { now_ns: 15 }, 15),
            Ok(CleanupEffect::SignalProcessGroup(Signal::Interrupt))
        );
        assert_eq!(owner.stage(), CleanupStage::Interrupt { deadline_ns: 35 });
        assert_eq!(
            owner.apply(CleanupEvent::InterruptDeadline { now_ns: 35 }, 35),
            Ok(CleanupEffect::SignalProcessGroup(Signal::Kill))
        );
        assert_eq!(owner.stage(), CleanupStage::Kill { deadline_ns: 65 });
        assert_eq!(
            owner.apply(CleanupEvent::KillDeadline { now_ns: 65 }, 65),
            Ok(CleanupEffect::TimedOut)
        );
        assert_eq!(owner.stage(), CleanupStage::TimedOut);
        assert_eq!(
            owner.apply(CleanupEvent::WorkerExited, 66),
            Err(CleanupError::InvalidTransition {
                stage: CleanupStage::TimedOut,
                event: "worker_exited"
            })
        );

        let mut poisoned = CleanupOwner::new(policy);
        assert_eq!(
            poisoned.apply(CleanupEvent::LockPoisoned, 0),
            Err(CleanupError::LockPoisoned)
        );
        assert_eq!(poisoned.stage(), CleanupStage::Poisoned);
        assert_eq!(
            poisoned.apply(CleanupEvent::Request { now_ns: 1 }, 1),
            Err(CleanupError::LockPoisoned)
        );
    }

    #[test]
    fn process_table_enforces_transitions_and_group_signals() -> TestResult {
        let mut table = ProcessTable::new();
        let worker = table.spawn(1)?;
        let child = table.spawn_descendant(worker, 1)?;
        assert_eq!(
            table.transition(worker, ProcessEvent::Exec),
            Ok(ProcessPhase::Running)
        );
        assert!(table.transition(worker, ProcessEvent::Reap).is_err());
        assert_eq!(
            table.transition(child, ProcessEvent::Exec),
            Ok(ProcessPhase::Running)
        );
        assert_eq!(
            table.transition(worker, ProcessEvent::Exit(ExitStatus::Code(0))),
            Ok(ProcessPhase::Exited(ExitStatus::Code(0)))
        );
        let reaped = table.reap(worker)?;
        assert_eq!(reaped, ExitStatus::Code(0));
        assert!(table.transition(worker, ProcessEvent::Reap).is_err());
        let killed = table.terminate_group(worker, Signal::Kill);
        assert_eq!(killed, vec![child]);
        assert_eq!(
            table.record(child).ok_or("child record")?.phase,
            ProcessPhase::Exited(ExitStatus::Signal(Signal::Kill))
        );
        let reaped_all = table.reap_all_exited()?;
        assert_eq!(reaped_all.len(), 1);
        assert!(table.unreaped_pids().is_empty());
        Ok(())
    }

    fn broker_trace_time(
        report: &SupervisorReport,
        needle: &str,
    ) -> Result<u64, Box<dyn std::error::Error>> {
        let entry = report
            .trace
            .iter()
            .find(|entry| entry.contains(needle))
            .ok_or_else(|| format!("missing broker trace {needle}: {:?}", report.trace))?;
        let raw = entry
            .split('|')
            .next()
            .ok_or_else(|| format!("missing broker trace timestamp for {needle}"))?;
        Ok(raw.parse::<u64>()?)
    }

    fn broker_effect_count(report: &SupervisorReport, expected: &str) -> usize {
        report
            .cleanup_effects
            .iter()
            .filter(|effect| effect.as_str() == expected)
            .count()
    }

    #[test]
    fn cleanup_broker_fault_matrix_replays_exact_hashes_and_bounds() -> TestResult {
        let cases = [
            (
                SupervisorFault::CleanupBrokerGraceful,
                SupervisorOutcome::Completed,
                0_u32,
            ),
            (
                SupervisorFault::CleanupBrokerForced,
                SupervisorOutcome::Escalated,
                1,
            ),
            (
                SupervisorFault::CleanupBrokerWatchdog,
                SupervisorOutcome::Escalated,
                2,
            ),
            (
                SupervisorFault::CleanupBrokerControlStall,
                SupervisorOutcome::Escalated,
                2,
            ),
            (
                SupervisorFault::CleanupBrokerRepeatedDeadline,
                SupervisorOutcome::Escalated,
                2,
            ),
        ];
        for (fault, expected_outcome, expected_escalations) in cases {
            let mut hashes = std::collections::BTreeSet::new();
            for seed in 1..=4 {
                let spec = SupervisorSpec::new(seed, fault);
                let first = run_cleanup_broker_simulation(&spec)?;
                let second = run_cleanup_broker_simulation(&spec)?;
                assert_eq!(first.trace_hash, second.trace_hash, "{fault:?} seed {seed}");
                assert_eq!(
                    first.output_hash, second.output_hash,
                    "{fault:?} seed {seed}"
                );
                assert_eq!(first.trace, second.trace);
                assert_eq!(first.cleanup_effects, second.cleanup_effects);
                assert_eq!(first.outcome, expected_outcome, "{fault:?} seed {seed}");
                assert_eq!(
                    first.cleanup_escalations, expected_escalations,
                    "{fault:?} seed {seed}"
                );
                assert!(first.steps > 0 && first.steps <= BROKER_MAX_STEPS);
                assert!(first.trace.len() <= TRACE_LIMIT);
                assert!(first.virtual_time_ns > 0 && first.virtual_time_ns <= 10_000_000_000);
                assert!(
                    first
                        .cleanup_effects
                        .iter()
                        .any(|effect| effect == "reply:begin_cleanup:accepted"),
                    "{fault:?} seed {seed}"
                );
                assert!(
                    first
                        .trace
                        .iter()
                        .any(|entry| entry.contains("|completion|exit=")),
                    "{fault:?} seed {seed}"
                );
                first.verify()?;
                hashes.insert(first.trace_hash.clone());
            }
            assert!(
                hashes.len() > 1,
                "{fault:?} produced one trace hash across seeds"
            );
        }
        Ok(())
    }

    #[test]
    fn cleanup_broker_graceful_tokens_duplicate_rejection_and_partial_frames() -> TestResult {
        let report = run_cleanup_broker_simulation(&SupervisorSpec::new(
            9,
            SupervisorFault::CleanupBrokerGraceful,
        ))?;
        assert_eq!(report.outcome, SupervisorOutcome::Completed);
        assert_eq!(report.cleanup_escalations, 0);
        assert_eq!(report.protocol_failures, 1);
        assert_eq!(report.process_reaped, 3);
        assert!(report.virtual_time_ns >= 200_000_000);
        assert!(report.virtual_time_ns < 1_000_000_000);
        let started_one = report
            .cleanup_effects
            .iter()
            .find(|effect| effect.starts_with("reply:start_viewer:started:token=1:port="))
            .ok_or("first viewer start effect")?;
        let started_two = report
            .cleanup_effects
            .iter()
            .find(|effect| effect.starts_with("reply:start_viewer:started:token=2:port="))
            .ok_or("second viewer start effect")?;
        assert!(!started_one.ends_with("port=0"));
        assert!(!started_two.ends_with("port=0"));
        assert_ne!(started_one, started_two);
        assert_eq!(
            broker_effect_count(&report, "reply:start_viewer:rejected"),
            3
        );
        assert_eq!(
            broker_effect_count(&report, "reply:viewer_status:running"),
            2
        );
        assert_eq!(
            broker_effect_count(&report, "reply:viewer_status:exited"),
            1
        );
        assert_eq!(
            broker_effect_count(&report, "reply:viewer_status:rejected"),
            4
        );
        assert_eq!(broker_effect_count(&report, "reply:stop_viewer:stopped"), 3);
        assert_eq!(
            broker_effect_count(&report, "reply:stop_viewer:rejected"),
            2
        );
        assert_eq!(
            broker_effect_count(&report, "reply:begin_cleanup:accepted"),
            2
        );
        assert_eq!(broker_effect_count(&report, "signal_viewer:SIGINT"), 2);
        assert_eq!(broker_effect_count(&report, "kill_viewer"), 0);
        assert_eq!(broker_effect_count(&report, "kill_worker"), 0);
        assert!(
            report
                .cleanup_effects
                .contains(&"diagnostic:unknown cleanup broker operation: 17".to_owned())
        );
        assert!(
            report
                .cleanup_effects
                .contains(&"diagnostic:owned viewer reaped; pid=300; forced=false".to_owned())
        );
        assert!(
            report
                .cleanup_effects
                .contains(&"diagnostic:owned viewer reaped; pid=301; forced=false".to_owned())
        );
        assert!(
            report
                .trace
                .iter()
                .any(|entry| entry.contains("|broker_read|7bytes:"))
        );
        assert!(
            report
                .trace
                .iter()
                .any(|entry| entry.contains("|broker_read|9bytes:"))
        );
        assert!(
            report
                .trace
                .iter()
                .any(|entry| entry.contains("|broker_frame|"))
        );
        report.verify()?;
        Ok(())
    }

    #[test]
    fn cleanup_broker_forced_ignored_interrupt_and_out_of_order_stop_rejection() -> TestResult {
        let report = run_cleanup_broker_simulation(&SupervisorSpec::new(
            3,
            SupervisorFault::CleanupBrokerForced,
        ))?;
        assert_eq!(report.outcome, SupervisorOutcome::Escalated);
        assert_eq!(report.cleanup_escalations, 1);
        assert_eq!(broker_effect_count(&report, "viewer_interrupt_ignored"), 0);
        assert!(
            report
                .trace
                .iter()
                .any(|entry| entry.contains("|viewer_interrupt_ignored|"))
        );
        assert_eq!(broker_effect_count(&report, "kill_viewer"), 1);
        assert_eq!(broker_effect_count(&report, "kill_worker"), 0);
        assert_eq!(
            broker_effect_count(&report, "reply:stop_viewer:rejected"),
            3
        );
        assert_eq!(
            broker_effect_count(&report, "reply:viewer_status:running"),
            2
        );
        assert_eq!(
            broker_effect_count(&report, "reply:viewer_status:exited"),
            1
        );
        assert_eq!(
            broker_effect_count(&report, "reply:start_viewer:rejected"),
            3
        );
        assert_eq!(
            broker_effect_count(&report, "reply:begin_cleanup:accepted"),
            1
        );
        assert!(
            report
                .cleanup_effects
                .contains(&"diagnostic:owned viewer reaped; pid=300; forced=true".to_owned())
        );
        let running_index = report
            .cleanup_effects
            .iter()
            .position(|effect| effect == "reply:viewer_status:running")
            .ok_or("viewer status response")?;
        let stop_rejected_index = report
            .cleanup_effects
            .iter()
            .position(|effect| effect == "reply:stop_viewer:rejected")
            .ok_or("stop viewer rejection")?;
        assert!(running_index < stop_rejected_index);
        let kill_time = broker_trace_time(&report, "|kill_viewer|")?;
        let worker_exit_time = broker_trace_time(&report, "|worker_exit|")?;
        assert!(kill_time < worker_exit_time);
        assert!(
            !report
                .cleanup_effects
                .iter()
                .any(|effect| effect.contains("cleanup deadline exceeded"))
        );
        assert!(report.virtual_time_ns >= 620_000_000);
        assert!(report.virtual_time_ns < 1_000_000_000);
        report.verify()?;
        Ok(())
    }

    #[test]
    fn cleanup_broker_watchdog_escalates_before_deadline() -> TestResult {
        let report = run_cleanup_broker_simulation(&SupervisorSpec::new(
            7,
            SupervisorFault::CleanupBrokerWatchdog,
        ))?;
        assert_eq!(report.outcome, SupervisorOutcome::Escalated);
        assert_eq!(report.cleanup_escalations, 2);
        assert!(
            report.cleanup_effects.iter().any(
                |effect| effect.starts_with("diagnostic:watchdog requested cleanup escalation")
            )
        );
        assert!(
            !report
                .cleanup_effects
                .iter()
                .any(|effect| effect.contains("cleanup deadline exceeded"))
        );
        assert_eq!(broker_effect_count(&report, "kill_viewer"), 1);
        assert_eq!(broker_effect_count(&report, "kill_worker"), 1);
        assert_eq!(
            broker_effect_count(&report, "reply:stop_viewer:rejected"),
            1
        );
        assert!(
            report
                .cleanup_effects
                .contains(&"diagnostic:owned viewer reaped; pid=300; forced=true".to_owned())
        );
        let signal_time = broker_trace_time(&report, "|signal|SIGUSR1")?;
        assert!(signal_time >= 120_000_000);
        assert!(report.virtual_time_ns < 250_000_000);
        report.verify()?;
        Ok(())
    }

    #[test]
    fn cleanup_broker_control_stall_triggers_cleanup_deadline_paths() -> TestResult {
        let report = run_cleanup_broker_simulation(&SupervisorSpec::new(
            5,
            SupervisorFault::CleanupBrokerControlStall,
        ))?;
        assert_eq!(report.outcome, SupervisorOutcome::Escalated);
        assert_eq!(report.cleanup_escalations, 2);
        assert_eq!(broker_effect_count(&report, "signal_worker:SIGINT"), 1);
        assert_eq!(broker_effect_count(&report, "signal_viewer:SIGINT"), 1);
        assert_eq!(broker_effect_count(&report, "kill_viewer"), 1);
        assert_eq!(broker_effect_count(&report, "kill_worker"), 1);
        assert_eq!(
            broker_effect_count(&report, "reply:begin_cleanup:accepted"),
            1
        );
        assert_eq!(
            broker_effect_count(&report, "reply:viewer_status:running"),
            1
        );
        assert_eq!(
            broker_effect_count(&report, "reply:start_viewer:rejected"),
            1
        );
        let stall_time =
            broker_trace_time(&report, "|diagnostic|capture control delivery stalled")?;
        let viewer_interrupt_time = broker_trace_time(&report, "|signal_viewer|SIGINT")?;
        let viewer_kill_time = broker_trace_time(&report, "|kill_viewer|")?;
        let deadline_time = broker_trace_time(&report, "|diagnostic|cleanup deadline exceeded")?;
        let worker_kill_time = broker_trace_time(&report, "|kill_worker|")?;
        assert_eq!(
            viewer_interrupt_time.saturating_sub(stall_time),
            2_500_000_000
        );
        assert_eq!(viewer_kill_time.saturating_sub(stall_time), 3_000_000_000);
        assert_eq!(deadline_time.saturating_sub(stall_time), 4_000_000_000);
        assert_eq!(worker_kill_time, deadline_time);
        assert!(report.virtual_time_ns >= deadline_time);
        assert!(report.virtual_time_ns < deadline_time + 100_000_000);
        report.verify()?;
        Ok(())
    }

    #[test]
    fn cleanup_broker_repeated_cleanup_preserves_first_deadline() -> TestResult {
        let report = run_cleanup_broker_simulation(&SupervisorSpec::new(
            11,
            SupervisorFault::CleanupBrokerRepeatedDeadline,
        ))?;
        assert_eq!(report.outcome, SupervisorOutcome::Escalated);
        assert_eq!(report.cleanup_escalations, 2);
        assert_eq!(
            broker_effect_count(&report, "reply:begin_cleanup:accepted"),
            3
        );
        assert_eq!(broker_effect_count(&report, "signal_viewer:SIGINT"), 1);
        assert_eq!(broker_effect_count(&report, "kill_viewer"), 1);
        assert_eq!(broker_effect_count(&report, "kill_worker"), 1);
        assert_eq!(
            broker_effect_count(&report, "reply:viewer_status:exited"),
            1
        );
        assert_eq!(
            broker_effect_count(&report, "reply:viewer_status:rejected"),
            1
        );
        assert_eq!(
            broker_effect_count(&report, "reply:stop_viewer:rejected"),
            2
        );
        assert!(
            report
                .cleanup_effects
                .contains(&"diagnostic:owned viewer reaped; pid=300; forced=true".to_owned())
        );
        let first_cleanup_time = broker_trace_time(&report, "|reply|begin_cleanup:accepted")?;
        let viewer_interrupt_time = broker_trace_time(&report, "|signal_viewer|SIGINT")?;
        let viewer_kill_time = broker_trace_time(&report, "|kill_viewer|")?;
        let worker_kill_time = broker_trace_time(&report, "|kill_worker|")?;
        assert_eq!(
            viewer_interrupt_time.saturating_sub(first_cleanup_time),
            2_500_000_000
        );
        assert_eq!(
            viewer_kill_time.saturating_sub(first_cleanup_time),
            3_000_000_000
        );
        assert_eq!(
            worker_kill_time.saturating_sub(first_cleanup_time),
            4_000_000_000
        );
        assert!(report.virtual_time_ns >= worker_kill_time);
        assert!(report.virtual_time_ns < first_cleanup_time + 4_100_000_000);
        report.verify()?;
        Ok(())
    }

    #[test]
    fn cleanup_broker_missing_completion_and_error_branches_are_typed() -> TestResult {
        let mut machine = BrokerCleanupMachine::prepare(SupervisorSpec::new(
            9,
            SupervisorFault::CleanupBrokerGraceful,
        ))?;
        machine.script.clear();
        let wakes: Vec<WakeId> = std::mem::take(&mut machine.scheduled_wakes);
        for wake in wakes {
            assert!(machine.kernel.cancel(wake).is_some());
        }
        machine.deadline_wake = None;
        let error = expect_err(machine.finish(), "missing cleanup broker completion")?;
        match error {
            SupervisorOracleError::MissingBrokerCompletion {
                phase,
                reaped,
                stages,
            } => {
                assert_eq!(phase, CleanupPhase::Running);
                assert_eq!(reaped, 0);
                assert_eq!(stages, vec![CleanupStage::Idle]);
            }
            other => return Err(format!("unexpected cleanup broker error: {other:?}").into()),
        }

        let mut missing_script = BrokerCleanupMachine::prepare(SupervisorSpec::new(
            9,
            SupervisorFault::CleanupBrokerGraceful,
        ))?;
        missing_script.script.clear();
        let missing = expect_err(
            missing_script.handle_script(0),
            "missing cleanup broker script step",
        )?;
        assert_eq!(
            missing,
            SupervisorOracleError::MissingBrokerScriptStep { index: 0 }
        );

        let unexpected = expect_err(
            broker_scenario(SupervisorFault::Baseline),
            "non-broker fault rejected by broker scenario",
        )?;
        assert!(matches!(
            &unexpected,
            SupervisorOracleError::UnexpectedBrokerFault {
                fault: SupervisorFault::Baseline
            }
        ));
        assert!(!unexpected.is_retryable());
        assert!(std::error::Error::source(&unexpected).is_none());
        Ok(())
    }

    #[test]
    fn wake_coalescing_bounds_notification_takes() -> TestResult {
        let mut wakes = WakeSet::new();
        assert!(wakes.signal(SupervisorWake::StdoutState));
        assert!(!wakes.signal(SupervisorWake::StdoutState));
        assert!(wakes.signal(SupervisorWake::Stderr));
        let combined = wakes.take().ok_or("coalesced wake")?;
        assert!(SupervisorWake::StdoutState.present(combined));
        assert!(SupervisorWake::Stderr.present(combined));
        assert!(wakes.take().is_none());
        assert_eq!(SimTime::from_nanoseconds(0).nanoseconds(), 0);
        Ok(())
    }
}
