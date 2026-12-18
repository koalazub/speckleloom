use std::fmt;

use capture_protocol_core::{ENVELOPE_PREFIX_BYTES, ProtocolError, declared_packet_length};

use crate::{Pid, Signal};

pub const BROKER_REQUEST_BYTES: usize = 16;
pub const BROKER_REJECTED_COMMAND: u64 = u64::MAX;
pub const CONTROL_READ_CHUNK_BYTES: usize = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewerToken(u64);

impl ViewerToken {
    pub const fn new(raw: u64) -> Option<Self> {
        if raw == 0 { None } else { Some(Self(raw)) }
    }

    pub const fn from_wire(raw: u64) -> Self {
        Self(raw)
    }

    pub const fn raw(self) -> u64 {
        self.0
    }

    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrokerOperation {
    StartViewer,
    ViewerStatus,
    StopViewer,
    BeginCleanup,
}

impl BrokerOperation {
    pub const fn wire_code(self) -> u64 {
        match self {
            Self::StartViewer => 1,
            Self::ViewerStatus => 2,
            Self::StopViewer => 3,
            Self::BeginCleanup => 4,
        }
    }

    pub fn decode(raw: u64) -> Result<Self, BrokerCodecError> {
        match raw {
            1 => Ok(Self::StartViewer),
            2 => Ok(Self::ViewerStatus),
            3 => Ok(Self::StopViewer),
            4 => Ok(Self::BeginCleanup),
            other => Err(BrokerCodecError::UnknownOperation(other)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrokerRequest {
    BeginCleanup,
    StartViewer,
    ViewerStatus { token: ViewerToken },
    StopViewer { token: ViewerToken },
}

impl BrokerRequest {
    pub const fn operation(self) -> BrokerOperation {
        match self {
            Self::StartViewer => BrokerOperation::StartViewer,
            Self::ViewerStatus { .. } => BrokerOperation::ViewerStatus,
            Self::StopViewer { .. } => BrokerOperation::StopViewer,
            Self::BeginCleanup => BrokerOperation::BeginCleanup,
        }
    }

    pub const fn token(self) -> Option<ViewerToken> {
        match self {
            Self::ViewerStatus { token } | Self::StopViewer { token } => Some(token),
            Self::BeginCleanup | Self::StartViewer => None,
        }
    }

    pub fn encode(self) -> [u8; BROKER_REQUEST_BYTES] {
        BrokerWire::request(self.operation(), self.token()).encode()
    }

    pub fn decode(bytes: &[u8; BROKER_REQUEST_BYTES]) -> Result<Self, BrokerCodecError> {
        let wire = BrokerWire::decode(bytes);
        let operation = BrokerOperation::decode(wire.command)?;
        let token = ViewerToken::from_wire(wire.argument);
        Ok(match operation {
            BrokerOperation::StartViewer => Self::StartViewer,
            BrokerOperation::ViewerStatus => Self::ViewerStatus { token },
            BrokerOperation::StopViewer => Self::StopViewer { token },
            BrokerOperation::BeginCleanup => Self::BeginCleanup,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrokerWire {
    command: u64,
    argument: u64,
}

impl BrokerWire {
    pub const REJECTED_COMMAND: u64 = BROKER_REJECTED_COMMAND;

    pub const fn request(operation: BrokerOperation, token: Option<ViewerToken>) -> Self {
        Self {
            command: operation.wire_code(),
            argument: match token {
                Some(token) => token.raw(),
                None => 0,
            },
        }
    }

    pub const fn accepted(command: u64, argument: u64) -> Self {
        Self { command, argument }
    }

    pub const fn rejected() -> Self {
        Self {
            command: Self::REJECTED_COMMAND,
            argument: 0,
        }
    }

    pub const fn is_rejected(self) -> bool {
        self.command == Self::REJECTED_COMMAND
    }

    pub fn encode(self) -> [u8; BROKER_REQUEST_BYTES] {
        let mut bytes = [0; BROKER_REQUEST_BYTES];
        let (command, argument) = bytes.split_at_mut(8);
        command.copy_from_slice(&self.command.to_le_bytes());
        argument.copy_from_slice(&self.argument.to_le_bytes());
        bytes
    }

    pub fn decode(bytes: &[u8; BROKER_REQUEST_BYTES]) -> Self {
        let mut command = [0; 8];
        let mut argument = [0; 8];
        let (command_bytes, argument_bytes) = bytes.split_at(8);
        command.copy_from_slice(command_bytes);
        argument.copy_from_slice(argument_bytes);
        Self {
            command: u64::from_le_bytes(command),
            argument: u64::from_le_bytes(argument),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeginCleanupReply {
    Accepted,
    Rejected,
}

impl BeginCleanupReply {
    pub fn encode(self) -> [u8; BROKER_REQUEST_BYTES] {
        match self {
            Self::Accepted => BrokerWire::accepted(0, 0).encode(),
            Self::Rejected => BrokerWire::rejected().encode(),
        }
    }

    pub fn decode(bytes: &[u8; BROKER_REQUEST_BYTES]) -> Self {
        if BrokerWire::decode(bytes).is_rejected() {
            Self::Rejected
        } else {
            Self::Accepted
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartViewerReply {
    Started { token: ViewerToken, port: u16 },
    Rejected,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BrokerReplyError {
    #[error("invalid owned viewer port: {source}")]
    InvalidPort {
        #[source]
        source: std::num::TryFromIntError,
    },
}

impl BrokerReplyError {
    pub const fn is_retryable(&self) -> bool {
        match self {
            Self::InvalidPort { .. } => false,
        }
    }
}

impl StartViewerReply {
    pub fn encode(self) -> [u8; BROKER_REQUEST_BYTES] {
        match self {
            Self::Started { token, port } => {
                BrokerWire::accepted(token.raw(), u64::from(port)).encode()
            }
            Self::Rejected => BrokerWire::rejected().encode(),
        }
    }

    pub fn decode(bytes: &[u8; BROKER_REQUEST_BYTES]) -> Result<Self, BrokerReplyError> {
        let wire = BrokerWire::decode(bytes);
        if wire.is_rejected() {
            return Ok(Self::Rejected);
        }
        let port = u16::try_from(wire.argument)
            .map_err(|source| BrokerReplyError::InvalidPort { source })?;
        Ok(Self::Started {
            token: ViewerToken::from_wire(wire.command),
            port,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewerStatusReply {
    Running,
    Exited,
    Rejected,
}

impl ViewerStatusReply {
    pub fn encode(self) -> [u8; BROKER_REQUEST_BYTES] {
        match self {
            Self::Running => BrokerWire::accepted(0, 0).encode(),
            Self::Exited => BrokerWire::accepted(1, 0).encode(),
            Self::Rejected => BrokerWire::rejected().encode(),
        }
    }

    pub fn decode(bytes: &[u8; BROKER_REQUEST_BYTES]) -> Self {
        let wire = BrokerWire::decode(bytes);
        if wire.is_rejected() {
            Self::Rejected
        } else if wire.command == 0 {
            Self::Running
        } else {
            Self::Exited
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopViewerReply {
    Stopped,
    Rejected,
}

impl StopViewerReply {
    pub fn encode(self) -> [u8; BROKER_REQUEST_BYTES] {
        match self {
            Self::Stopped => BrokerWire::accepted(0, 0).encode(),
            Self::Rejected => BrokerWire::rejected().encode(),
        }
    }

    pub fn decode(bytes: &[u8; BROKER_REQUEST_BYTES]) -> Self {
        if BrokerWire::decode(bytes).is_rejected() {
            Self::Rejected
        } else {
            Self::Stopped
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BrokerCodecError {
    #[error("unknown cleanup broker operation: {0}")]
    UnknownOperation(u64),
}

impl BrokerCodecError {
    pub const fn operation(self) -> u64 {
        match self {
            Self::UnknownOperation(operation) => operation,
        }
    }

    pub const fn is_retryable(&self) -> bool {
        match self {
            Self::UnknownOperation(_) => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrokerReply {
    BeginCleanup(BeginCleanupReply),
    StartViewer(StartViewerReply),
    ViewerStatus(ViewerStatusReply),
    StopViewer(StopViewerReply),
}

impl BrokerReply {
    pub fn encode(self) -> [u8; BROKER_REQUEST_BYTES] {
        match self {
            Self::BeginCleanup(reply) => reply.encode(),
            Self::StartViewer(reply) => reply.encode(),
            Self::ViewerStatus(reply) => reply.encode(),
            Self::StopViewer(reply) => reply.encode(),
        }
    }

    pub fn describe(self) -> String {
        match self {
            Self::BeginCleanup(BeginCleanupReply::Accepted) => "begin_cleanup:accepted".to_owned(),
            Self::BeginCleanup(BeginCleanupReply::Rejected) => "begin_cleanup:rejected".to_owned(),
            Self::StartViewer(StartViewerReply::Started { token, port }) => {
                format!("start_viewer:started:token={}:port={port}", token.raw())
            }
            Self::StartViewer(StartViewerReply::Rejected) => "start_viewer:rejected".to_owned(),
            Self::ViewerStatus(ViewerStatusReply::Running) => "viewer_status:running".to_owned(),
            Self::ViewerStatus(ViewerStatusReply::Exited) => "viewer_status:exited".to_owned(),
            Self::ViewerStatus(ViewerStatusReply::Rejected) => "viewer_status:rejected".to_owned(),
            Self::StopViewer(StopViewerReply::Stopped) => "stop_viewer:stopped".to_owned(),
            Self::StopViewer(StopViewerReply::Rejected) => "stop_viewer:rejected".to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrokerFrameReader {
    frame: [u8; BROKER_REQUEST_BYTES],
    filled: usize,
}

impl Default for BrokerFrameReader {
    fn default() -> Self {
        Self::new()
    }
}

impl BrokerFrameReader {
    pub const fn new() -> Self {
        Self {
            frame: [0; BROKER_REQUEST_BYTES],
            filled: 0,
        }
    }

    pub const fn filled(&self) -> usize {
        self.filled
    }

    pub const fn remaining_capacity(&self) -> usize {
        BROKER_REQUEST_BYTES.saturating_sub(self.filled)
    }

    pub fn spare_mut(&mut self) -> &mut [u8] {
        let filled = self.filled.min(BROKER_REQUEST_BYTES);
        let (_, spare) = self.frame.split_at_mut(filled);
        spare
    }

    pub fn commit(&mut self, count: usize) {
        let available = self.remaining_capacity();
        self.filled = self.filled.saturating_add(count.min(available));
    }

    pub fn take_frame(&mut self) -> Option<[u8; BROKER_REQUEST_BYTES]> {
        if self.filled != BROKER_REQUEST_BYTES {
            return None;
        }
        let frame = self.frame;
        self.filled = 0;
        self.frame = [0; BROKER_REQUEST_BYTES];
        Some(frame)
    }

    pub fn push(&mut self, chunk: &[u8]) -> Option<[u8; BROKER_REQUEST_BYTES]> {
        let take = chunk.len().min(self.remaining_capacity());
        let end = self.filled.saturating_add(take);
        if take > 0
            && let (Some(target), Some(source)) =
                (self.frame.get_mut(self.filled..end), chunk.get(..take))
        {
            target.copy_from_slice(source);
            self.filled = end;
        }
        self.take_frame()
    }

    pub fn reset(&mut self) {
        self.filled = 0;
        self.frame = [0; BROKER_REQUEST_BYTES];
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BrokerControlError {
    #[error("invalid capture control packet length: {0}")]
    InvalidLength(#[source] ProtocolError),
}

impl BrokerControlError {
    pub const fn is_retryable(&self) -> bool {
        match self {
            Self::InvalidLength(_) => false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ControlFrameBuffer {
    buffer: Vec<u8>,
}

impl ControlFrameBuffer {
    pub const fn new() -> Self {
        Self { buffer: Vec::new() }
    }

    pub fn len(&self) -> usize {
        self.buffer.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }

    pub fn required_bytes(&self) -> Result<usize, BrokerControlError> {
        if self.buffer.len() < ENVELOPE_PREFIX_BYTES {
            return Ok(ENVELOPE_PREFIX_BYTES);
        }
        let mut prefix = [0_u8; ENVELOPE_PREFIX_BYTES];
        if let Some(bytes) = self.buffer.get(..ENVELOPE_PREFIX_BYTES) {
            prefix.copy_from_slice(bytes);
        }
        let declared = declared_packet_length(prefix).map_err(BrokerControlError::InvalidLength)?;
        Ok(declared + ENVELOPE_PREFIX_BYTES)
    }

    pub fn append(&mut self, bytes: &[u8]) {
        self.buffer.extend_from_slice(bytes);
    }

    pub fn is_complete(&self, required: usize) -> bool {
        required > ENVELOPE_PREFIX_BYTES && self.buffer.len() == required
    }

    pub fn take(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.buffer)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ControlReadPlan {
    pub required: usize,
    pub max_bytes: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingControl {
    bytes: Vec<u8>,
    offset: usize,
    deadline_ns: u64,
}

impl PendingControl {
    pub fn new(bytes: Vec<u8>, now_ns: u64, budget_ns: u64) -> Self {
        Self {
            bytes,
            offset: 0,
            deadline_ns: now_ns.saturating_add(budget_ns),
        }
    }

    pub fn remaining(&self) -> &[u8] {
        self.bytes.get(self.offset..).unwrap_or_default()
    }

    pub fn advance(&mut self, count: usize) -> bool {
        self.offset = self.offset.saturating_add(count).min(self.bytes.len());
        self.offset == self.bytes.len()
    }

    pub fn deadline_ns(&self) -> u64 {
        self.deadline_ns
    }

    pub fn is_empty(&self) -> bool {
        self.remaining().is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CleanupBrokerPolicy {
    pub control_delivery_budget_ns: u64,
    pub cleanup_budget_ns: u64,
    pub viewer_interrupt_ns: u64,
    pub viewer_kill_ns: u64,
    pub viewer_stop_grace_ns: u64,
}

impl CleanupBrokerPolicy {
    pub const fn new(
        control_delivery_budget_ns: u64,
        cleanup_budget_ns: u64,
        viewer_interrupt_ns: u64,
        viewer_kill_ns: u64,
        viewer_stop_grace_ns: u64,
    ) -> Self {
        Self {
            control_delivery_budget_ns,
            cleanup_budget_ns,
            viewer_interrupt_ns,
            viewer_kill_ns,
            viewer_stop_grace_ns,
        }
    }

    pub const fn production() -> Self {
        Self::new(
            250_000_000,
            4_000_000_000,
            2_500_000_000,
            3_000_000_000,
            500_000_000,
        )
    }
}

pub const PRODUCTION_BROKER_POLICY: CleanupBrokerPolicy = CleanupBrokerPolicy::production();

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CleanupPhase {
    #[default]
    Running,
    Stopping {
        started_at_ns: u64,
    },
    Failed {
        started_at_ns: Option<u64>,
    },
}

impl CleanupPhase {
    pub fn started_at(self) -> Option<u64> {
        match self {
            Self::Running => None,
            Self::Stopping { started_at_ns } => Some(started_at_ns),
            Self::Failed { started_at_ns } => started_at_ns,
        }
    }

    pub fn failed(self) -> bool {
        matches!(self, Self::Failed { .. })
    }

    pub fn stop(&mut self, now_ns: u64) {
        *self = match *self {
            Self::Running => Self::Stopping {
                started_at_ns: now_ns,
            },
            Self::Stopping { started_at_ns } => Self::Stopping { started_at_ns },
            Self::Failed {
                started_at_ns: Some(started_at_ns),
            } => Self::Failed {
                started_at_ns: Some(started_at_ns),
            },
            Self::Failed {
                started_at_ns: None,
            } => Self::Failed {
                started_at_ns: Some(now_ns),
            },
        };
    }

    pub fn fail(&mut self) {
        *self = match *self {
            Self::Running => Self::Failed {
                started_at_ns: None,
            },
            Self::Stopping { started_at_ns } => Self::Failed {
                started_at_ns: Some(started_at_ns),
            },
            Self::Failed { started_at_ns } => Self::Failed { started_at_ns },
        };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessExit {
    Code(i32),
    Signal(i32),
}

impl ProcessExit {
    pub const fn success(self) -> bool {
        matches!(self, Self::Code(0))
    }
}

impl fmt::Display for ProcessExit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Code(code) => write!(formatter, "exit status: {code}"),
            Self::Signal(signal) => match signal {
                2 => formatter.write_str("signal: 2 (SIGINT)"),
                6 => formatter.write_str("signal: 6 (SIGABRT)"),
                9 => formatter.write_str("signal: 9 (SIGKILL)"),
                10 => formatter.write_str("signal: 10 (SIGUSR1)"),
                11 => formatter.write_str("signal: 11 (SIGSEGV)"),
                13 => formatter.write_str("signal: 13 (SIGPIPE)"),
                15 => formatter.write_str("signal: 15 (SIGTERM)"),
                _ => write!(formatter, "signal: {signal}"),
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnedProcessState {
    Running,
    Signalled { deadline_ns: Option<u64> },
    Killed,
    Exited { status: ProcessExit, forced: bool },
}

impl OwnedProcessState {
    pub const fn alive(self) -> bool {
        matches!(self, Self::Running | Self::Signalled { .. })
    }

    pub const fn killed(self) -> bool {
        matches!(self, Self::Killed | Self::Exited { forced: true, .. })
    }

    pub const fn exited(self) -> bool {
        matches!(self, Self::Exited { .. })
    }

    pub const fn deadline_ns(self) -> Option<u64> {
        match self {
            Self::Signalled { deadline_ns } => deadline_ns,
            Self::Running | Self::Killed | Self::Exited { .. } => None,
        }
    }

    pub const fn exit_status(self) -> Option<ProcessExit> {
        match self {
            Self::Exited { status, .. } => Some(status),
            Self::Running | Self::Signalled { .. } | Self::Killed => None,
        }
    }

    pub const fn signal(self, signal: Signal) -> Self {
        match signal {
            Signal::Kill => {
                if self.exited() {
                    self
                } else {
                    Self::Killed
                }
            }
            Signal::Interrupt | Signal::User1 => {
                if self.exited() {
                    self
                } else if matches!(self, Self::Running) {
                    Self::Signalled { deadline_ns: None }
                } else {
                    self
                }
            }
        }
    }

    pub const fn interrupt(self, deadline_ns: u64) -> Self {
        let signalled = self.signal(Signal::Interrupt);
        if signalled.alive() {
            Self::Signalled {
                deadline_ns: Some(deadline_ns),
            }
        } else {
            signalled
        }
    }

    pub const fn kill(self) -> Self {
        self.signal(Signal::Kill)
    }

    pub const fn exited_with(self, status: ProcessExit) -> Self {
        if self.exited() {
            self
        } else {
            Self::Exited {
                status,
                forced: self.killed(),
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StopReply {
    #[default]
    NotExpected,
    Pending,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReapReport {
    #[default]
    Pending,
    Reported,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StdinState {
    #[default]
    Open,
    Closed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LeaseState {
    #[default]
    Active,
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ViewerLeaseError {
    #[error("invalid owned viewer lease")]
    InvalidOwnedLease,
    #[error("the owned viewer lease was already stopped")]
    AlreadyStopped,
    #[error("native cleanup owner rejected the operation or forced viewer termination")]
    Rejected,
}

impl ViewerLeaseError {
    pub const fn is_retryable(&self) -> bool {
        match self {
            Self::InvalidOwnedLease | Self::AlreadyStopped | Self::Rejected => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeasePresence {
    Running,
    Exited,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewerLeaseCore {
    token: ViewerToken,
    port: u16,
    state: LeaseState,
}

impl ViewerLeaseCore {
    pub fn from_reply(reply: StartViewerReply) -> Result<Self, ViewerLeaseError> {
        match reply {
            StartViewerReply::Rejected => Err(ViewerLeaseError::Rejected),
            StartViewerReply::Started { token, port } if token.is_zero() || port == 0 => {
                Err(ViewerLeaseError::InvalidOwnedLease)
            }
            StartViewerReply::Started { token, port } => Ok(Self {
                token,
                port,
                state: LeaseState::Active,
            }),
        }
    }

    pub const fn token(&self) -> ViewerToken {
        self.token
    }

    pub const fn port(&self) -> u16 {
        self.port
    }

    pub const fn state(&self) -> LeaseState {
        self.state
    }

    pub fn presence_request(&self) -> Result<BrokerRequest, ViewerLeaseError> {
        match self.state {
            LeaseState::Stopped => Err(ViewerLeaseError::AlreadyStopped),
            LeaseState::Active => Ok(BrokerRequest::ViewerStatus { token: self.token }),
        }
    }

    pub fn apply_presence_reply(
        &self,
        reply: ViewerStatusReply,
    ) -> Result<LeasePresence, ViewerLeaseError> {
        match reply {
            ViewerStatusReply::Running => Ok(LeasePresence::Running),
            ViewerStatusReply::Exited => Ok(LeasePresence::Exited),
            ViewerStatusReply::Rejected => Err(ViewerLeaseError::Rejected),
        }
    }

    pub fn stop_request(&self) -> Option<BrokerRequest> {
        match self.state {
            LeaseState::Stopped => None,
            LeaseState::Active => Some(BrokerRequest::StopViewer { token: self.token }),
        }
    }

    pub fn apply_stop_reply(&mut self, reply: StopViewerReply) -> Result<(), ViewerLeaseError> {
        match reply {
            StopViewerReply::Stopped => {
                self.state = LeaseState::Stopped;
                Ok(())
            }
            StopViewerReply::Rejected => Err(ViewerLeaseError::Rejected),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrokerDiagnostic {
    UnknownOperation(u64),
    ViewerReaped {
        pid: Pid,
        forced: bool,
    },
    ChildrenReaped {
        worker_status: ProcessExit,
        forced: bool,
    },
    ControlDeliveryStalled,
    CleanupDeadlineExceeded,
    WatchdogEscalation,
    OwnerFailed,
}

impl fmt::Display for BrokerDiagnostic {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownOperation(operation) => {
                write!(formatter, "unknown cleanup broker operation: {operation}")
            }
            Self::ViewerReaped { pid, forced } => {
                write!(formatter, "owned viewer reaped; pid={pid}; forced={forced}")
            }
            Self::ChildrenReaped {
                worker_status,
                forced,
            } => write!(
                formatter,
                "owned children reaped; worker_status={worker_status}; forced={forced}"
            ),
            Self::ControlDeliveryStalled => {
                formatter.write_str("capture control delivery stalled; cleanup requested")
            }
            Self::CleanupDeadlineExceeded => formatter.write_str(
                "cleanup deadline exceeded; forced termination is not finalization; pending recordings remain incomplete or unconfirmed",
            ),
            Self::WatchdogEscalation => {
                formatter.write_str("watchdog requested cleanup escalation; forced termination is not finalization")
            }
            Self::OwnerFailed => {
                formatter.write_str("cleanup owner failed; forced termination is not finalization")
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrokerOwnerEffect {
    Reply(BrokerReply),
    Diagnostic(BrokerDiagnostic),
    SpawnViewer,
    SignalViewer(Signal),
    KillViewer,
    SignalWorker(Signal),
    KillWorker,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BrokerOwnerError {
    #[error("{0}")]
    Control(#[source] BrokerControlError),
    #[error("viewer ownership generation exhausted")]
    ViewerOwnershipGenerationExhausted,
    #[error("viewer ownership token is invalid")]
    InvalidViewerToken,
}

impl BrokerOwnerError {
    pub const fn is_retryable(&self) -> bool {
        match self {
            Self::Control(error) => error.is_retryable(),
            Self::ViewerOwnershipGenerationExhausted | Self::InvalidViewerToken => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrokerExit {
    Success,
    Failure,
    Forced,
}

impl BrokerExit {
    pub const fn exit_code(self) -> u8 {
        match self {
            Self::Success => 0,
            Self::Failure => 1,
            Self::Forced => 124,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Forced => "forced",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrokerCompletion {
    pub worker_status: ProcessExit,
    pub forced: bool,
    pub exit: BrokerExit,
    pub diagnostic: BrokerDiagnostic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewerOwnership {
    pub pid: Pid,
    pub token: ViewerToken,
    pub process: OwnedProcessState,
    pub stop_reply: StopReply,
    pub reap: ReapReport,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrokerOwnerEvent<'a> {
    BrokerFrame([u8; BROKER_REQUEST_BYTES]),
    BrokerClosed,
    ViewerSpawned {
        pid: Pid,
        port: u16,
    },
    ViewerSpawnFailed,
    ViewerExitObserved(ProcessExit),
    WorkerExitObserved(ProcessExit),
    Reap {
        worker_exit: Option<ProcessExit>,
        viewer_exit: Option<ProcessExit>,
    },
    Signal(Signal),
    Deadlines,
    ControlBytes {
        bytes: &'a [u8],
        plan: ControlReadPlan,
    },
    ControlClosed,
    ControlWritten {
        count: usize,
    },
    OwnerError,
}

#[derive(Clone, Copy, Debug)]
enum ForceReason {
    Deadline,
    Watchdog,
    Error,
}

impl ForceReason {
    const fn diagnostic(self) -> BrokerDiagnostic {
        match self {
            Self::Deadline => BrokerDiagnostic::CleanupDeadlineExceeded,
            Self::Watchdog => BrokerDiagnostic::WatchdogEscalation,
            Self::Error => BrokerDiagnostic::OwnerFailed,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrokerOwner {
    policy: CleanupBrokerPolicy,
    phase: CleanupPhase,
    viewer: Option<ViewerOwnership>,
    worker: OwnedProcessState,
    next_token: u64,
    stdin: StdinState,
    control_input: ControlFrameBuffer,
    pending: Option<PendingControl>,
    broker_closed: bool,
}

impl BrokerOwner {
    pub fn new(policy: CleanupBrokerPolicy) -> Self {
        Self {
            policy,
            phase: CleanupPhase::Running,
            viewer: None,
            worker: OwnedProcessState::Running,
            next_token: 0,
            stdin: StdinState::Open,
            control_input: ControlFrameBuffer::new(),
            pending: None,
            broker_closed: false,
        }
    }

    pub fn policy(&self) -> CleanupBrokerPolicy {
        self.policy
    }

    pub fn phase(&self) -> CleanupPhase {
        self.phase
    }

    pub fn worker_state(&self) -> OwnedProcessState {
        self.worker
    }

    pub fn viewer_ownership(&self) -> Option<ViewerOwnership> {
        self.viewer
    }

    pub fn viewer_token(&self) -> Option<ViewerToken> {
        self.viewer.map(|viewer| viewer.token)
    }

    pub fn worker_is_exited(&self) -> bool {
        self.worker.exited()
    }

    pub fn viewer_is_exited(&self) -> bool {
        self.viewer
            .as_ref()
            .is_none_or(|viewer| viewer.process.exited())
    }

    pub fn stdin_closed(&self) -> bool {
        matches!(self.stdin, StdinState::Closed)
    }

    pub fn broker_closed(&self) -> bool {
        self.broker_closed
    }

    pub fn has_pending_control(&self) -> bool {
        self.pending.is_some()
    }

    pub fn pending_control_remaining(&self) -> Option<&[u8]> {
        self.pending.as_ref().map(PendingControl::remaining)
    }

    pub fn control_input_len(&self) -> usize {
        self.control_input.len()
    }

    pub fn pending_control_deadline_ns(&self) -> Option<u64> {
        self.pending.as_ref().map(PendingControl::deadline_ns)
    }

    pub fn control_read_plan(&self) -> Result<Option<ControlReadPlan>, BrokerOwnerError> {
        if self.stdin_closed() || self.pending.is_some() {
            return Ok(None);
        }
        let required = self
            .control_input
            .required_bytes()
            .map_err(BrokerOwnerError::Control)?;
        let max_bytes = required
            .saturating_sub(self.control_input.len())
            .min(CONTROL_READ_CHUNK_BYTES);
        Ok(Some(ControlReadPlan {
            required,
            max_bytes,
        }))
    }

    pub fn viewer_request_requires_probe(&self, request: BrokerRequest) -> bool {
        match request {
            BrokerRequest::ViewerStatus { token } | BrokerRequest::StopViewer { token } => self
                .viewer
                .as_ref()
                .is_some_and(|viewer| viewer.token == token && !viewer.process.exited()),
            BrokerRequest::BeginCleanup | BrokerRequest::StartViewer => false,
        }
    }

    pub fn next_deadline_ns(&self) -> Option<u64> {
        let mut next = self
            .viewer
            .as_ref()
            .and_then(|viewer| viewer.process.deadline_ns());
        if let Some(pending) = &self.pending {
            let deadline = pending.deadline_ns();
            next = Some(match next {
                Some(previous) => previous.min(deadline),
                None => deadline,
            });
        }
        if let Some(start) = self.phase.started_at() {
            let viewer_running = self
                .viewer
                .as_ref()
                .is_some_and(|viewer| matches!(viewer.process, OwnedProcessState::Running));
            let viewer_alive = self
                .viewer
                .as_ref()
                .is_some_and(|viewer| viewer.process.alive());
            for (enabled, duration) in [
                (viewer_running, self.policy.viewer_interrupt_ns),
                (viewer_alive, self.policy.viewer_kill_ns),
                (self.worker.alive(), self.policy.cleanup_budget_ns),
            ] {
                if enabled {
                    let deadline = start.saturating_add(duration);
                    next = Some(match next {
                        Some(previous) => previous.min(deadline),
                        None => deadline,
                    });
                }
            }
        }
        next
    }

    pub fn completion(&self) -> Option<BrokerCompletion> {
        let worker_status = self.worker.exit_status()?;
        if self
            .viewer
            .as_ref()
            .is_some_and(|viewer| !viewer.process.exited())
        {
            return None;
        }
        let forced = self.phase.failed();
        let exit = if forced {
            BrokerExit::Forced
        } else if worker_status.success() {
            BrokerExit::Success
        } else {
            BrokerExit::Failure
        };
        Some(BrokerCompletion {
            worker_status,
            forced,
            exit,
            diagnostic: BrokerDiagnostic::ChildrenReaped {
                worker_status,
                forced,
            },
        })
    }

    fn start_viewer_rejected(&self) -> bool {
        self.phase.started_at().is_some()
            || self.viewer.as_ref().is_some_and(|viewer| {
                !viewer.process.exited() || viewer.stop_reply == StopReply::Pending
            })
    }

    fn signal_worker(&mut self, signal: Signal, effects: &mut Vec<BrokerOwnerEffect>) {
        if self.worker.exited() {
            return;
        }
        self.worker = self.worker.signal(signal);
        effects.push(BrokerOwnerEffect::SignalWorker(signal));
    }

    fn interrupt_viewer(&mut self, now_ns: u64, effects: &mut Vec<BrokerOwnerEffect>) {
        let deadline_ns = now_ns.saturating_add(self.policy.viewer_stop_grace_ns);
        let Some(viewer) = self.viewer.as_mut() else {
            return;
        };
        if !matches!(viewer.process, OwnedProcessState::Running) {
            return;
        }
        viewer.process = viewer.process.interrupt(deadline_ns);
        effects.push(BrokerOwnerEffect::SignalViewer(Signal::Interrupt));
    }

    fn kill_viewer(&mut self) -> bool {
        let Some(viewer) = self.viewer.as_mut() else {
            return false;
        };
        if !viewer.process.alive() {
            return false;
        }
        viewer.process = viewer.process.kill();
        true
    }

    fn force(&mut self, reason: ForceReason, effects: &mut Vec<BrokerOwnerEffect>) {
        self.phase.fail();
        if let Some(viewer) = self.viewer.as_mut()
            && !viewer.process.exited()
        {
            viewer.process = viewer.process.kill();
            effects.push(BrokerOwnerEffect::KillViewer);
        }
        if !self.worker.exited() {
            self.worker = self.worker.kill();
            effects.push(BrokerOwnerEffect::KillWorker);
        }
        effects.push(BrokerOwnerEffect::Diagnostic(reason.diagnostic()));
    }

    pub fn apply<F: Fn(&[u8]) -> bool>(
        &mut self,
        event: BrokerOwnerEvent<'_>,
        now_ns: u64,
        is_shutdown: F,
    ) -> Result<Vec<BrokerOwnerEffect>, BrokerOwnerError> {
        let mut effects = Vec::new();
        match event {
            BrokerOwnerEvent::BrokerClosed => {
                self.broker_closed = true;
                self.phase.stop(now_ns);
            }
            BrokerOwnerEvent::BrokerFrame(frame) => match BrokerRequest::decode(&frame) {
                Err(error) => {
                    effects.push(BrokerOwnerEffect::Diagnostic(
                        BrokerDiagnostic::UnknownOperation(error.operation()),
                    ));
                    effects.push(BrokerOwnerEffect::Reply(BrokerReply::BeginCleanup(
                        BeginCleanupReply::Rejected,
                    )));
                }
                Ok(BrokerRequest::BeginCleanup) => {
                    self.phase.stop(now_ns);
                    effects.push(BrokerOwnerEffect::Reply(BrokerReply::BeginCleanup(
                        BeginCleanupReply::Accepted,
                    )));
                }
                Ok(BrokerRequest::StartViewer) => {
                    if self.start_viewer_rejected() {
                        effects.push(BrokerOwnerEffect::Reply(BrokerReply::StartViewer(
                            StartViewerReply::Rejected,
                        )));
                    } else {
                        effects.push(BrokerOwnerEffect::SpawnViewer);
                    }
                }
                Ok(BrokerRequest::ViewerStatus { token }) => {
                    let reply = match self.viewer.as_ref().filter(|viewer| viewer.token == token) {
                        None => ViewerStatusReply::Rejected,
                        Some(viewer) if viewer.process.exited() => ViewerStatusReply::Exited,
                        Some(_) => ViewerStatusReply::Running,
                    };
                    effects.push(BrokerOwnerEffect::Reply(BrokerReply::ViewerStatus(reply)));
                }
                Ok(BrokerRequest::StopViewer { token }) => {
                    {
                        let Some(viewer) =
                            self.viewer.as_mut().filter(|viewer| viewer.token == token)
                        else {
                            effects.push(BrokerOwnerEffect::Reply(BrokerReply::StopViewer(
                                StopViewerReply::Rejected,
                            )));
                            return Ok(effects);
                        };
                        if viewer.process.exited() {
                            let reply = if viewer.process.killed() {
                                StopViewerReply::Rejected
                            } else {
                                StopViewerReply::Stopped
                            };
                            effects.push(BrokerOwnerEffect::Reply(BrokerReply::StopViewer(reply)));
                            return Ok(effects);
                        }
                        viewer.stop_reply = StopReply::Pending;
                    }
                    self.interrupt_viewer(now_ns, &mut effects);
                }
            },
            BrokerOwnerEvent::ViewerSpawned { pid, port } => {
                self.next_token = self
                    .next_token
                    .checked_add(1)
                    .ok_or(BrokerOwnerError::ViewerOwnershipGenerationExhausted)?;
                let token = ViewerToken::new(self.next_token)
                    .ok_or(BrokerOwnerError::InvalidViewerToken)?;
                self.viewer = Some(ViewerOwnership {
                    pid,
                    token,
                    process: OwnedProcessState::Running,
                    stop_reply: StopReply::NotExpected,
                    reap: ReapReport::Pending,
                });
                effects.push(BrokerOwnerEffect::Reply(BrokerReply::StartViewer(
                    StartViewerReply::Started { token, port },
                )));
            }
            BrokerOwnerEvent::ViewerSpawnFailed => {
                effects.push(BrokerOwnerEffect::Reply(BrokerReply::StartViewer(
                    StartViewerReply::Rejected,
                )));
            }
            BrokerOwnerEvent::ViewerExitObserved(status) => {
                if let Some(viewer) = self.viewer.as_mut()
                    && !viewer.process.exited()
                {
                    viewer.process = viewer.process.exited_with(status);
                }
            }
            BrokerOwnerEvent::WorkerExitObserved(status) => {
                if !self.worker.exited() {
                    self.worker = self.worker.exited_with(status);
                }
            }
            BrokerOwnerEvent::Reap {
                worker_exit,
                viewer_exit,
            } => {
                if let Some(status) = worker_exit
                    && !self.worker.exited()
                {
                    self.worker = self.worker.exited_with(status);
                }
                if let Some(status) = viewer_exit
                    && let Some(viewer) = self.viewer.as_mut()
                    && !viewer.process.exited()
                {
                    viewer.process = viewer.process.exited_with(status);
                }
                if let Some(viewer) = self.viewer.as_mut() {
                    if viewer.process.exited() && viewer.reap == ReapReport::Pending {
                        viewer.reap = ReapReport::Reported;
                        effects.push(BrokerOwnerEffect::Diagnostic(
                            BrokerDiagnostic::ViewerReaped {
                                pid: viewer.pid,
                                forced: viewer.process.killed(),
                            },
                        ));
                    }
                    if viewer.process.exited() && viewer.stop_reply == StopReply::Pending {
                        viewer.stop_reply = StopReply::NotExpected;
                        let reply = if viewer.process.killed() {
                            StopViewerReply::Rejected
                        } else {
                            StopViewerReply::Stopped
                        };
                        effects.push(BrokerOwnerEffect::Reply(BrokerReply::StopViewer(reply)));
                    }
                }
                if self.worker.exited() {
                    self.phase.stop(now_ns);
                    self.interrupt_viewer(now_ns, &mut effects);
                }
            }
            BrokerOwnerEvent::Signal(signal) => {
                self.phase.stop(now_ns);
                match signal {
                    Signal::User1 => self.force(ForceReason::Watchdog, &mut effects),
                    Signal::Interrupt | Signal::Kill => {
                        self.signal_worker(Signal::Interrupt, &mut effects);
                    }
                }
            }
            BrokerOwnerEvent::Deadlines => {
                let control_deadline_due = self
                    .pending
                    .as_ref()
                    .is_some_and(|pending| now_ns >= pending.deadline_ns());
                if control_deadline_due {
                    self.pending = None;
                    self.stdin = StdinState::Closed;
                    self.phase.fail();
                    self.phase.stop(now_ns);
                    self.signal_worker(Signal::Interrupt, &mut effects);
                    effects.push(BrokerOwnerEffect::Diagnostic(
                        BrokerDiagnostic::ControlDeliveryStalled,
                    ));
                }
                if let Some(start) = self.phase.started_at() {
                    if now_ns >= start.saturating_add(self.policy.viewer_interrupt_ns) {
                        self.interrupt_viewer(now_ns, &mut effects);
                    }
                    if now_ns >= start.saturating_add(self.policy.viewer_kill_ns)
                        && self.kill_viewer()
                    {
                        self.phase.fail();
                        effects.push(BrokerOwnerEffect::KillViewer);
                    }
                    if now_ns >= start.saturating_add(self.policy.cleanup_budget_ns)
                        && self.worker.alive()
                    {
                        self.force(ForceReason::Deadline, &mut effects);
                    }
                }
                let viewer_deadline_due = self
                    .viewer
                    .as_ref()
                    .and_then(|viewer| viewer.process.deadline_ns())
                    .is_some_and(|deadline| now_ns >= deadline);
                if viewer_deadline_due && self.kill_viewer() {
                    self.phase.fail();
                    effects.push(BrokerOwnerEffect::KillViewer);
                }
            }
            BrokerOwnerEvent::ControlBytes { bytes, plan } => {
                self.control_input.append(bytes);
                if self.control_input.is_complete(plan.required) {
                    let frame = self.control_input.take();
                    if is_shutdown(&frame) {
                        self.phase.stop(now_ns);
                    }
                    self.pending = Some(PendingControl::new(
                        frame,
                        now_ns,
                        self.policy.control_delivery_budget_ns,
                    ));
                }
            }
            BrokerOwnerEvent::ControlClosed => {
                self.stdin = StdinState::Closed;
                self.phase.stop(now_ns);
                self.signal_worker(Signal::Interrupt, &mut effects);
            }
            BrokerOwnerEvent::ControlWritten { count } => {
                if let Some(pending) = self.pending.as_mut()
                    && pending.advance(count)
                {
                    self.pending = None;
                }
            }
            BrokerOwnerEvent::OwnerError => {
                self.force(ForceReason::Error, &mut effects);
            }
        }
        Ok(effects)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn owner() -> BrokerOwner {
        BrokerOwner::new(PRODUCTION_BROKER_POLICY)
    }

    fn viewer_token(raw: u64) -> Result<ViewerToken, String> {
        ViewerToken::new(raw).ok_or_else(|| format!("viewer token {raw} must be nonzero"))
    }

    fn expect_err<T, E>(result: Result<T, E>, context: &str) -> Result<E, String> {
        match result {
            Ok(_) => Err(format!("expected {context}")),
            Err(error) => Ok(error),
        }
    }

    fn start_viewer(owner: &mut BrokerOwner, pid: u32, port: u16, now_ns: u64) -> TestResult {
        assert_eq!(
            owner.apply(
                BrokerOwnerEvent::BrokerFrame(BrokerRequest::StartViewer.encode()),
                now_ns,
                |_| false
            )?,
            vec![BrokerOwnerEffect::SpawnViewer]
        );
        assert_eq!(
            owner.apply(
                BrokerOwnerEvent::ViewerSpawned {
                    pid: Pid(pid),
                    port,
                },
                now_ns,
                |_| false
            )?,
            vec![BrokerOwnerEffect::Reply(BrokerReply::StartViewer(
                StartViewerReply::Started {
                    token: viewer_token(1)?,
                    port,
                }
            ))]
        );
        Ok(())
    }

    #[test]
    fn broker_wire_contract_preserves_fixed_little_endian_frames() -> TestResult {
        assert_eq!(
            BrokerRequest::BeginCleanup.encode(),
            [4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(
            BrokerRequest::StartViewer.encode(),
            [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        let token = viewer_token(42)?;
        let status = BrokerRequest::ViewerStatus { token };
        let mut expected = [0_u8; BROKER_REQUEST_BYTES];
        let (command, argument) = expected.split_at_mut(8);
        command.copy_from_slice(&2_u64.to_le_bytes());
        argument.copy_from_slice(&42_u64.to_le_bytes());
        assert_eq!(status.encode(), expected);
        assert_eq!(BrokerRequest::decode(&expected), Ok(status));
        let stop = BrokerRequest::StopViewer { token };
        assert_eq!(
            StopViewerReply::decode(&stop.encode()),
            StopViewerReply::Stopped
        );
        let rejected = BrokerWire::rejected().encode();
        assert!(BrokerWire::decode(&rejected).is_rejected());
        assert_eq!(
            BeginCleanupReply::decode(&rejected),
            BeginCleanupReply::Rejected
        );
        assert_eq!(
            StartViewerReply::decode(&rejected),
            Ok(StartViewerReply::Rejected)
        );
        assert_eq!(
            ViewerStatusReply::decode(&rejected),
            ViewerStatusReply::Rejected
        );
        assert_eq!(
            StopViewerReply::decode(&rejected),
            StopViewerReply::Rejected
        );
        let mut unknown = BrokerRequest::BeginCleanup.encode();
        let (unknown_command, _) = unknown.split_at_mut(8);
        unknown_command.copy_from_slice(&17_u64.to_le_bytes());
        assert_eq!(
            BrokerRequest::decode(&unknown),
            Err(BrokerCodecError::UnknownOperation(17))
        );
        let invalid_port = BrokerWire::accepted(5, u64::from(u16::MAX) + 1).encode();
        let error = expect_err(
            StartViewerReply::decode(&invalid_port),
            "invalid owned viewer port",
        )?;
        assert!(matches!(&error, BrokerReplyError::InvalidPort { .. }));
        let port_source =
            std::error::Error::source(&error).ok_or("viewer port conversion source")?;
        assert!(port_source.is::<std::num::TryFromIntError>());
        assert!(!error.is_retryable());
        assert_eq!(ViewerToken::new(0), None);
        assert!(ViewerToken::from_wire(0).is_zero());
        assert_eq!(ViewerToken::from_wire(9).raw(), 9);
        Ok(())
    }

    #[test]
    fn broker_frame_reader_and_control_frame_buffer_share_incremental_codec() -> TestResult {
        let frame = BrokerRequest::ViewerStatus {
            token: viewer_token(7)?,
        }
        .encode();
        let mut reader = BrokerFrameReader::new();
        let prefix = frame.get(..5).ok_or("frame prefix")?;
        assert!(reader.push(prefix).is_none());
        assert_eq!(reader.filled(), 5);
        let suffix = frame.get(5..).ok_or("frame suffix")?;
        let completed = reader.push(suffix).ok_or("completed frame")?;
        assert_eq!(completed, frame);
        assert_eq!(reader.filled(), 0);
        assert!(reader.take_frame().is_none());

        let mut buffer = ControlFrameBuffer::new();
        assert_eq!(
            buffer.required_bytes(),
            Ok(capture_protocol_core::ENVELOPE_PREFIX_BYTES)
        );
        buffer.append(&[8, 0, 0, 0]);
        assert_eq!(buffer.required_bytes(), Ok(12));
        assert!(!buffer.is_complete(12));
        buffer.append(&[80, 67, 65, 80, 1, 0, 0, 0]);
        assert!(buffer.is_complete(12));
        assert_eq!(buffer.take().len(), 12);
        assert!(buffer.is_empty());
        buffer.append(&[1, 0, 0, 0]);
        let invalid =
            BrokerControlError::InvalidLength(capture_protocol_core::ProtocolError::InvalidLength);
        assert_eq!(buffer.required_bytes(), Err(invalid.clone()));
        let source = std::error::Error::source(&invalid);
        assert!(source.is_some());
        assert!(!invalid.is_retryable());
        assert_eq!(
            invalid.to_string(),
            "invalid capture control packet length: The capture protocol message has an invalid length. Restart capture and retry."
        );
        Ok(())
    }

    #[test]
    fn broker_owner_enforces_tokens_leases_and_duplicate_start_rejection() -> TestResult {
        let mut owner = owner();
        start_viewer(&mut owner, 300, 41000, 10)?;
        assert_eq!(
            owner.viewer_ownership().ok_or("viewer ownership")?.token,
            viewer_token(1)?
        );
        assert_eq!(owner.phase(), CleanupPhase::Running);
        assert_eq!(
            owner.apply(
                BrokerOwnerEvent::BrokerFrame(BrokerRequest::StartViewer.encode()),
                20,
                |_| false
            )?,
            vec![BrokerOwnerEffect::Reply(BrokerReply::StartViewer(
                StartViewerReply::Rejected
            ))]
        );
        for stale in [ViewerToken::from_wire(0), ViewerToken::from_wire(99)] {
            assert_eq!(
                owner.apply(
                    BrokerOwnerEvent::BrokerFrame(BrokerRequest::ViewerStatus { token: stale }.encode()),
                    30,
                    |_| false
                )?,
                vec![BrokerOwnerEffect::Reply(BrokerReply::ViewerStatus(
                    ViewerStatusReply::Rejected
                ))]
            );
            assert_eq!(
                owner.apply(
                    BrokerOwnerEvent::BrokerFrame(BrokerRequest::StopViewer { token: stale }.encode()),
                    31,
                    |_| false
                )?,
                vec![BrokerOwnerEffect::Reply(BrokerReply::StopViewer(
                    StopViewerReply::Rejected
                ))]
            );
        }
        let valid = viewer_token(1)?;
        assert_eq!(
            owner.apply(
                BrokerOwnerEvent::BrokerFrame(
                    BrokerRequest::ViewerStatus { token: valid }.encode()
                ),
                40,
                |_| false
            )?,
            vec![BrokerOwnerEffect::Reply(BrokerReply::ViewerStatus(
                ViewerStatusReply::Running
            ))]
        );
        assert_eq!(
            owner.apply(
                BrokerOwnerEvent::BrokerFrame(
                    BrokerRequest::StopViewer { token: valid }.encode()
                ),
                50,
                |_| false
            )?,
            vec![BrokerOwnerEffect::SignalViewer(Signal::Interrupt)]
        );
        assert_eq!(
            owner.apply(
                BrokerOwnerEvent::Reap {
                    worker_exit: None,
                    viewer_exit: Some(ProcessExit::Signal(2)),
                },
                60,
                |_| false
            )?,
            vec![
                BrokerOwnerEffect::Diagnostic(BrokerDiagnostic::ViewerReaped {
                    pid: Pid(300),
                    forced: false,
                }),
                BrokerOwnerEffect::Reply(BrokerReply::StopViewer(StopViewerReply::Stopped)),
            ]
        );
        assert_eq!(
            owner.apply(
                BrokerOwnerEvent::BrokerFrame(
                    BrokerRequest::ViewerStatus { token: valid }.encode()
                ),
                70,
                |_| false
            )?,
            vec![BrokerOwnerEffect::Reply(BrokerReply::ViewerStatus(
                ViewerStatusReply::Exited
            ))]
        );
        assert_eq!(
            owner.apply(
                BrokerOwnerEvent::BrokerFrame(
                    BrokerRequest::StopViewer { token: valid }.encode()
                ),
                71,
                |_| false
            )?,
            vec![BrokerOwnerEffect::Reply(BrokerReply::StopViewer(
                StopViewerReply::Stopped
            ))]
        );
        assert_eq!(
            owner.apply(
                BrokerOwnerEvent::BrokerFrame(BrokerRequest::StartViewer.encode()),
                80,
                |_| false
            )?,
            vec![BrokerOwnerEffect::SpawnViewer]
        );
        assert_eq!(
            owner.apply(
                BrokerOwnerEvent::ViewerSpawned {
                    pid: Pid(301),
                    port: 41001,
                },
                80,
                |_| false
            )?,
            vec![BrokerOwnerEffect::Reply(BrokerReply::StartViewer(
                StartViewerReply::Started {
                    token: viewer_token(2)?,
                    port: 41001,
                }
            ))]
        );
        assert_eq!(
            owner.apply(
                BrokerOwnerEvent::BrokerFrame(
                    BrokerRequest::StopViewer { token: valid }.encode()
                ),
                90,
                |_| false
            )?,
            vec![BrokerOwnerEffect::Reply(BrokerReply::StopViewer(
                StopViewerReply::Rejected
            ))]
        );
        Ok(())
    }

    #[test]
    fn lease_core_fences_invalid_zero_and_already_stopped_operations() -> TestResult {
        assert_eq!(
            expect_err(
                ViewerLeaseCore::from_reply(StartViewerReply::Rejected),
                "rejected lease"
            )?,
            ViewerLeaseError::Rejected
        );
        assert_eq!(
            expect_err(
                ViewerLeaseCore::from_reply(StartViewerReply::Started {
                    token: ViewerToken::from_wire(0),
                    port: 1,
                }),
                "zero lease token"
            )?,
            ViewerLeaseError::InvalidOwnedLease
        );
        assert_eq!(
            expect_err(
                ViewerLeaseCore::from_reply(StartViewerReply::Started {
                    token: viewer_token(3)?,
                    port: 0,
                }),
                "zero lease port"
            )?,
            ViewerLeaseError::InvalidOwnedLease
        );
        let mut lease = ViewerLeaseCore::from_reply(StartViewerReply::Started {
            token: viewer_token(3)?,
            port: 42000,
        })?;
        assert_eq!(lease.token(), viewer_token(3)?);
        assert_eq!(lease.port(), 42000);
        assert_eq!(lease.state(), LeaseState::Active);
        assert_eq!(
            lease.presence_request(),
            Ok(BrokerRequest::ViewerStatus {
                token: viewer_token(3)?
            })
        );
        let rejected = expect_err(
            lease.apply_presence_reply(ViewerStatusReply::Rejected),
            "rejected presence reply",
        )?;
        assert_eq!(rejected, ViewerLeaseError::Rejected);
        assert!(!rejected.is_retryable());
        assert_eq!(
            lease.stop_request(),
            Some(BrokerRequest::StopViewer {
                token: viewer_token(3)?
            })
        );
        let rejected = expect_err(
            lease.apply_stop_reply(StopViewerReply::Rejected),
            "rejected stop reply",
        )?;
        assert_eq!(rejected, ViewerLeaseError::Rejected);
        assert_eq!(lease.state(), LeaseState::Active);
        assert_eq!(lease.apply_stop_reply(StopViewerReply::Stopped), Ok(()));
        assert_eq!(lease.state(), LeaseState::Stopped);
        assert_eq!(lease.stop_request(), None);
        let stopped = expect_err(lease.presence_request(), "stopped lease presence")?;
        assert_eq!(stopped, ViewerLeaseError::AlreadyStopped);
        assert_eq!(
            stopped.to_string(),
            "the owned viewer lease was already stopped"
        );
        Ok(())
    }

    #[test]
    fn cleanup_phase_preserves_first_start_through_repeats_and_failure() {
        let mut phase = CleanupPhase::Running;
        assert_eq!(phase.started_at(), None);
        assert!(!phase.failed());
        phase.stop(10);
        assert_eq!(phase.started_at(), Some(10));
        phase.stop(20);
        assert_eq!(phase.started_at(), Some(10));
        phase.fail();
        assert!(phase.failed());
        assert_eq!(phase.started_at(), Some(10));
        phase.stop(30);
        assert_eq!(phase.started_at(), Some(10));
        let mut failed = CleanupPhase::Running;
        failed.fail();
        assert_eq!(failed.started_at(), None);
        failed.stop(40);
        assert_eq!(failed.started_at(), Some(40));
    }

    #[test]
    fn broker_owner_deadlines_interrupt_kill_and_watchdog_paths() -> TestResult {
        let mut owner = owner();
        start_viewer(&mut owner, 300, 41000, 10)?;
        assert_eq!(
            owner.apply(
                BrokerOwnerEvent::BrokerFrame(BrokerRequest::BeginCleanup.encode()),
                20,
                |_| false
            )?,
            vec![BrokerOwnerEffect::Reply(BrokerReply::BeginCleanup(
                BeginCleanupReply::Accepted
            ))]
        );
        assert_eq!(owner.phase(), CleanupPhase::Stopping { started_at_ns: 20 });
        assert_eq!(
            owner.apply(
                BrokerOwnerEvent::BrokerFrame(BrokerRequest::BeginCleanup.encode()),
                100,
                |_| false
            )?,
            vec![BrokerOwnerEffect::Reply(BrokerReply::BeginCleanup(
                BeginCleanupReply::Accepted
            ))]
        );
        assert_eq!(owner.phase(), CleanupPhase::Stopping { started_at_ns: 20 });
        assert_eq!(owner.next_deadline_ns(), Some(20 + 2_500_000_000));
        assert_eq!(
            owner.apply(BrokerOwnerEvent::Deadlines, 20 + 2_499_999_999, |_| false)?,
            Vec::<BrokerOwnerEffect>::new()
        );
        assert_eq!(
            owner.apply(BrokerOwnerEvent::Deadlines, 20 + 2_500_000_000, |_| false)?,
            vec![BrokerOwnerEffect::SignalViewer(Signal::Interrupt)]
        );
        assert_eq!(
            owner
                .viewer_ownership()
                .ok_or("viewer ownership")?
                .process,
            OwnedProcessState::Signalled {
                deadline_ns: Some(20 + 3_000_000_000)
            }
        );
        assert_eq!(
            owner.apply(BrokerOwnerEvent::Deadlines, 20 + 3_000_000_000, |_| false)?,
            vec![BrokerOwnerEffect::KillViewer]
        );
        assert!(owner.phase().failed());
        assert_eq!(
            owner.apply(
                BrokerOwnerEvent::Reap {
                    worker_exit: None,
                    viewer_exit: Some(ProcessExit::Signal(9)),
                },
                20 + 3_000_000_001,
                |_| false
            )?,
            vec![BrokerOwnerEffect::Diagnostic(
                BrokerDiagnostic::ViewerReaped {
                    pid: Pid(300),
                    forced: true,
                }
            )]
        );
        assert_eq!(
            owner.apply(BrokerOwnerEvent::Deadlines, 20 + 4_000_000_000, |_| false)?,
            vec![
                BrokerOwnerEffect::KillWorker,
                BrokerOwnerEffect::Diagnostic(BrokerDiagnostic::CleanupDeadlineExceeded),
            ]
        );
        assert_eq!(
            owner.apply(
                BrokerOwnerEvent::Reap {
                    worker_exit: Some(ProcessExit::Signal(9)),
                    viewer_exit: None,
                },
                20 + 4_000_000_001,
                |_| false
            )?,
            Vec::<BrokerOwnerEffect>::new()
        );
        let completion = owner.completion().ok_or("broker completion")?;
        assert_eq!(completion.exit, BrokerExit::Forced);
        assert!(completion.forced);
        assert_eq!(completion.worker_status, ProcessExit::Signal(9));

        let mut watchdog_owner = self::owner();
        start_viewer(&mut watchdog_owner, 300, 41000, 0)?;
        let effects = watchdog_owner.apply(BrokerOwnerEvent::Signal(Signal::User1), 10, |_| false)?;
        assert_eq!(
            effects,
            vec![
                BrokerOwnerEffect::KillViewer,
                BrokerOwnerEffect::KillWorker,
                BrokerOwnerEffect::Diagnostic(BrokerDiagnostic::WatchdogEscalation),
            ]
        );
        assert!(watchdog_owner.phase().failed());
        Ok(())
    }

    #[test]
    fn broker_owner_control_stall_deadline_preserves_first_start() -> TestResult {
        let mut owner = owner();
        start_viewer(&mut owner, 300, 41000, 0)?;
        let frame = vec![8, 0, 0, 0, 80, 67, 65, 80, 1, 0, 0, 0];
        let mut plan = owner
            .control_read_plan()?
            .ok_or("initial control read plan")?;
        assert_eq!(plan.required, 4);
        assert_eq!(
            owner.apply(
                BrokerOwnerEvent::ControlBytes {
                    bytes: frame.get(..4).ok_or("frame prefix")?,
                    plan,
                },
                10,
                |_| false
            )?,
            Vec::<BrokerOwnerEffect>::new()
        );
        plan = owner
            .control_read_plan()?
            .ok_or("second control read plan")?;
        assert_eq!(plan.required, 12);
        assert_eq!(
            owner.apply(
                BrokerOwnerEvent::ControlBytes {
                    bytes: frame.get(4..).ok_or("frame suffix")?,
                    plan,
                },
                10,
                |_| false
            )?,
            Vec::<BrokerOwnerEffect>::new()
        );
        assert_eq!(owner.pending_control_deadline_ns(), Some(10 + 250_000_000));
        assert_eq!(owner.next_deadline_ns(), Some(10 + 250_000_000));
        assert_eq!(
            owner.apply(BrokerOwnerEvent::Deadlines, 10 + 250_000_000, |_| false)?,
            vec![
                BrokerOwnerEffect::SignalWorker(Signal::Interrupt),
                BrokerOwnerEffect::Diagnostic(BrokerDiagnostic::ControlDeliveryStalled),
            ]
        );
        assert!(owner.stdin_closed());
        assert_eq!(
            owner.phase(),
            CleanupPhase::Failed {
                started_at_ns: Some(10 + 250_000_000)
            }
        );
        assert_eq!(
            owner.apply(
                BrokerOwnerEvent::BrokerFrame(BrokerRequest::BeginCleanup.encode()),
                10 + 300_000_000,
                |_| false
            )?,
            vec![BrokerOwnerEffect::Reply(BrokerReply::BeginCleanup(
                BeginCleanupReply::Accepted
            ))]
        );
        assert_eq!(
            owner.phase(),
            CleanupPhase::Failed {
                started_at_ns: Some(10 + 250_000_000)
            }
        );
        assert_eq!(
            owner.next_deadline_ns(),
            Some(10 + 250_000_000 + 2_500_000_000)
        );
        Ok(())
    }

    #[test]
    fn broker_owner_control_write_completion_and_shutdown_detection() -> TestResult {
        let mut owner = owner();
        let frame = vec![8, 0, 0, 0, 80, 67, 65, 80, 1, 0, 0, 0];
        let plan = owner
            .control_read_plan()?
            .ok_or("initial control read plan")?;
        owner.apply(
            BrokerOwnerEvent::ControlBytes {
                bytes: frame.get(..4).ok_or("frame prefix")?,
                plan,
            },
            0,
            |_| false,
        )?;
        let plan = owner
            .control_read_plan()?
            .ok_or("second control read plan")?;
        owner.apply(
            BrokerOwnerEvent::ControlBytes {
                bytes: frame.get(4..).ok_or("frame suffix")?,
                plan,
            },
            1,
            |packet| packet == frame.as_slice(),
        )?;
        assert_eq!(owner.phase(), CleanupPhase::Stopping { started_at_ns: 1 });
        assert_eq!(owner.pending_control_remaining(), Some(frame.as_slice()));
        owner.apply(BrokerOwnerEvent::ControlWritten { count: 5 }, 2, |_| false)?;
        assert_eq!(
            owner.pending_control_remaining(),
            Some(frame.get(5..).ok_or("remaining frame")?)
        );
        owner.apply(BrokerOwnerEvent::ControlWritten { count: 7 }, 3, |_| false)?;
        assert!(!owner.has_pending_control());
        assert_eq!(
            owner.apply(BrokerOwnerEvent::ControlClosed, 4, |_| false)?,
            vec![BrokerOwnerEffect::SignalWorker(Signal::Interrupt)]
        );
        assert!(owner.stdin_closed());
        assert_eq!(owner.phase(), CleanupPhase::Stopping { started_at_ns: 1 });
        assert_eq!(owner.control_read_plan(), Ok(None));
        Ok(())
    }

    #[test]
    fn broker_owner_errors_preserve_typed_sources_and_reject_generation_exhaustion() -> TestResult {
        let mut owner = owner();
        owner.control_input.append(&[1, 0, 0, 0]);
        let control_error = expect_err(owner.control_read_plan(), "invalid control length")?;
        let control_source =
            std::error::Error::source(&control_error).ok_or("control error source")?;
        assert!(control_source.is::<BrokerControlError>());
        let protocol_source =
            std::error::Error::source(control_source).ok_or("protocol error source")?;
        assert!(protocol_source.is::<capture_protocol_core::ProtocolError>());
        assert!(!control_error.is_retryable());

        owner.next_token = u64::MAX;
        let exhausted = expect_err(
            owner.apply(
                BrokerOwnerEvent::ViewerSpawned {
                    pid: Pid(400),
                    port: 41000,
                },
                1,
                |_| false,
            ),
            "exhausted viewer ownership generation",
        )?;
        assert_eq!(
            exhausted,
            BrokerOwnerError::ViewerOwnershipGenerationExhausted
        );
        assert!(!exhausted.is_retryable());
        Ok(())
    }
}
