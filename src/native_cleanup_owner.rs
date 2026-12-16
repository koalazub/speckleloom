use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener},
    os::{
        fd::{AsRawFd, RawFd},
        unix::net::UnixStream,
    },
    process::{Child, ChildStdin, Command, ExitCode, ExitStatus, Stdio},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use crate::unix_lifecycle::{
    Event, EventFflags, EventFilter, EventFlags, Kqueue as Queue, NonBlocking, ProcessGroupId,
    descriptor_ident, prepare_child_command, read_descriptor, set_nonblocking,
    signal_process_group,
    signals::{self, InstalledSignal, Signal},
    spawn_in_new_process_group, take_inherited_unix_stream,
};

pub const CLEANUP_BUDGET: Duration = Duration::from_secs(4);
const VIEWER_INTERRUPT_AT: Duration = Duration::from_millis(2500);
const VIEWER_KILL_AT: Duration = Duration::from_secs(3);
const VIEWER_STOP_GRACE: Duration = Duration::from_millis(500);
const CONTROL_DELIVERY_BUDGET: Duration = Duration::from_millis(250);
const BROKER_FD: &str = "PROPHESEE_CLEANUP_BROKER_FD";
const MAX_PACKET: usize = 4 * 1024 * 1024 + 4;
const REQUEST_BYTES: usize = 16;
static RESET_SIGNALS: [Signal; 3] = [Signal::Interrupt, Signal::Terminate, Signal::User1];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ViewerToken(u64);

impl ViewerToken {
    fn new(raw: u64) -> Option<Self> {
        (raw != 0).then_some(Self(raw))
    }

    fn from_wire(raw: u64) -> Self {
        Self(raw)
    }

    fn raw(self) -> u64 {
        self.0
    }

    fn is_zero(self) -> bool {
        self.0 == 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BrokerOperation {
    StartViewer,
    ViewerStatus,
    StopViewer,
    BeginCleanup,
}

impl BrokerOperation {
    fn wire_code(self) -> u64 {
        match self {
            Self::StartViewer => 1,
            Self::ViewerStatus => 2,
            Self::StopViewer => 3,
            Self::BeginCleanup => 4,
        }
    }

    fn decode(raw: u64) -> Result<Self, BrokerCodecError> {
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
enum BrokerRequest {
    BeginCleanup,
    StartViewer,
    ViewerStatus { token: ViewerToken },
    StopViewer { token: ViewerToken },
}

impl BrokerRequest {
    fn operation(self) -> BrokerOperation {
        match self {
            Self::StartViewer => BrokerOperation::StartViewer,
            Self::ViewerStatus { .. } => BrokerOperation::ViewerStatus,
            Self::StopViewer { .. } => BrokerOperation::StopViewer,
            Self::BeginCleanup => BrokerOperation::BeginCleanup,
        }
    }

    fn token(self) -> Option<ViewerToken> {
        match self {
            Self::ViewerStatus { token } | Self::StopViewer { token } => Some(token),
            Self::BeginCleanup | Self::StartViewer => None,
        }
    }

    fn encode(self) -> [u8; REQUEST_BYTES] {
        BrokerWire::request(self.operation(), self.token()).encode()
    }

    fn decode(bytes: &[u8; REQUEST_BYTES]) -> Result<Self, BrokerCodecError> {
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
struct BrokerWire {
    command: u64,
    argument: u64,
}

impl BrokerWire {
    const REJECTED_COMMAND: u64 = u64::MAX;

    fn request(operation: BrokerOperation, token: Option<ViewerToken>) -> Self {
        Self {
            command: operation.wire_code(),
            argument: token.map_or(0, ViewerToken::raw),
        }
    }

    fn accepted(command: u64, argument: u64) -> Self {
        Self { command, argument }
    }

    fn rejected() -> Self {
        Self {
            command: Self::REJECTED_COMMAND,
            argument: 0,
        }
    }

    fn is_rejected(self) -> bool {
        self.command == Self::REJECTED_COMMAND
    }

    fn encode(self) -> [u8; REQUEST_BYTES] {
        let mut bytes = [0; REQUEST_BYTES];
        bytes[..8].copy_from_slice(&self.command.to_le_bytes());
        bytes[8..].copy_from_slice(&self.argument.to_le_bytes());
        bytes
    }

    fn decode(bytes: &[u8; REQUEST_BYTES]) -> Self {
        let mut command = [0; 8];
        let mut argument = [0; 8];
        command.copy_from_slice(&bytes[..8]);
        argument.copy_from_slice(&bytes[8..]);
        Self {
            command: u64::from_le_bytes(command),
            argument: u64::from_le_bytes(argument),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BeginCleanupReply {
    Accepted,
    Rejected,
}

impl BeginCleanupReply {
    fn encode(self) -> [u8; REQUEST_BYTES] {
        match self {
            Self::Accepted => BrokerWire::accepted(0, 0).encode(),
            Self::Rejected => BrokerWire::rejected().encode(),
        }
    }

    fn decode(bytes: &[u8; REQUEST_BYTES]) -> Self {
        if BrokerWire::decode(bytes).is_rejected() {
            Self::Rejected
        } else {
            Self::Accepted
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StartViewerReply {
    Started { token: ViewerToken, port: u16 },
    Rejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BrokerReplyError {
    InvalidPort,
}

impl std::fmt::Display for BrokerReplyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidPort => formatter.write_str("invalid owned viewer port"),
        }
    }
}

impl StartViewerReply {
    fn encode(self) -> [u8; REQUEST_BYTES] {
        match self {
            Self::Started { token, port } => {
                BrokerWire::accepted(token.raw(), u64::from(port)).encode()
            }
            Self::Rejected => BrokerWire::rejected().encode(),
        }
    }

    fn decode(bytes: &[u8; REQUEST_BYTES]) -> Result<Self, BrokerReplyError> {
        let wire = BrokerWire::decode(bytes);
        if wire.is_rejected() {
            return Ok(Self::Rejected);
        }
        let port = match u16::try_from(wire.argument) {
            Ok(port) => port,
            Err(_) => return Err(BrokerReplyError::InvalidPort),
        };
        Ok(Self::Started {
            token: ViewerToken::from_wire(wire.command),
            port,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ViewerStatusReply {
    Running,
    Exited,
    Rejected,
}

impl ViewerStatusReply {
    fn encode(self) -> [u8; REQUEST_BYTES] {
        match self {
            Self::Running => BrokerWire::accepted(0, 0).encode(),
            Self::Exited => BrokerWire::accepted(1, 0).encode(),
            Self::Rejected => BrokerWire::rejected().encode(),
        }
    }

    fn decode(bytes: &[u8; REQUEST_BYTES]) -> Self {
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
enum StopViewerReply {
    Stopped,
    Rejected,
}

impl StopViewerReply {
    fn encode(self) -> [u8; REQUEST_BYTES] {
        match self {
            Self::Stopped => BrokerWire::accepted(0, 0).encode(),
            Self::Rejected => BrokerWire::rejected().encode(),
        }
    }

    fn decode(bytes: &[u8; REQUEST_BYTES]) -> Self {
        if BrokerWire::decode(bytes).is_rejected() {
            Self::Rejected
        } else {
            Self::Stopped
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BrokerCodecError {
    UnknownOperation(u64),
}

fn fixed_u32(bytes: &[u8]) -> Result<u32, io::Error> {
    let mut array = [0; 4];
    let source = bytes
        .get(..4)
        .ok_or_else(|| io::Error::other("capture control header is truncated"))?;
    array.copy_from_slice(source);
    Ok(u32::from_le_bytes(array))
}

struct Signals(Vec<InstalledSignal>);

impl Signals {
    fn new(queue: &Queue) -> io::Result<Self> {
        let mut installed = Self(Vec::new());
        for signal in RESET_SIGNALS {
            let restore = signals::ignore(signal)?;
            installed.0.push(restore);
            let ident = match usize::try_from(signal.number()) {
                Ok(ident) => ident,
                Err(error) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("cleanup signal is out of range: {error}"),
                    ));
                }
            };
            queue.register(Event::new(
                ident,
                EventFilter::Signal,
                EventFlags::ADD,
                EventFflags::NONE,
            )?)?;
        }
        Ok(installed)
    }
}

impl Drop for Signals {
    fn drop(&mut self) {
        while let Some(restore) = self.0.pop() {
            let _ = restore.restore();
        }
    }
}

fn prepare_child(command: &mut Command, inherited: Option<RawFd>) {
    prepare_child_command(command, &RESET_SIGNALS, inherited);
}

#[derive(Clone, Copy, Debug)]
enum ProcessState {
    Running,
    Signalled { deadline: Option<Instant> },
    Killed,
    Exited { status: ExitStatus, forced: bool },
}

impl ProcessState {
    fn alive(self) -> bool {
        matches!(self, Self::Running | Self::Signalled { .. })
    }

    fn killed(self) -> bool {
        matches!(self, Self::Killed | Self::Exited { forced: true, .. })
    }

    fn exited(self) -> bool {
        matches!(self, Self::Exited { .. })
    }

    fn deadline(self) -> Option<Instant> {
        match self {
            Self::Signalled { deadline } => deadline,
            Self::Running | Self::Killed | Self::Exited { .. } => None,
        }
    }

    fn exit_status(self) -> Option<ExitStatus> {
        match self {
            Self::Exited { status, .. } => Some(status),
            Self::Running | Self::Signalled { .. } | Self::Killed => None,
        }
    }
}

struct OwnedProcess {
    child: Child,
    state: ProcessState,
}

impl OwnedProcess {
    fn spawn(command: &mut Command, queue: &Queue) -> io::Result<Self> {
        let mut process = Self {
            child: spawn_in_new_process_group(command)?,
            state: ProcessState::Running,
        };
        let registration = Event::process(
            process.child.id(),
            EventFlags::ADD | EventFlags::ONESHOT,
            EventFflags::EXIT,
        )
        .and_then(|event| queue.register(event));
        if let Err(error) = registration {
            process.reap()?;
            if !process.state.exited() {
                return Err(error);
            }
        }
        Ok(process)
    }

    fn signal(&mut self, signal: Signal) -> io::Result<()> {
        self.reap()?;
        if self.state.exited() {
            return Ok(());
        }
        let group = ProcessGroupId::from_child_id(self.child.id()).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "kill({}) process group {} failed: {error}",
                    signal.number(),
                    self.child.id()
                ),
            )
        })?;
        if let Err(error) = signal_process_group(group, signal) {
            if error.raw_os_error() == Some(libc::EPERM) {
                self.reap()?;
                if self.state.exited() {
                    return Ok(());
                }
            }
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(io::Error::new(
                    error.kind(),
                    format!(
                        "kill({}) process group {} failed: {error}",
                        signal.number(),
                        self.child.id()
                    ),
                ));
            }
        }
        if signal == Signal::Kill {
            if !self.state.exited() {
                self.state = ProcessState::Killed;
            }
        } else if matches!(self.state, ProcessState::Running) {
            self.state = ProcessState::Signalled { deadline: None };
        }
        Ok(())
    }

    fn interrupt(&mut self, deadline: Instant) -> io::Result<()> {
        self.signal(Signal::Interrupt)?;
        if self.state.alive() {
            self.state = ProcessState::Signalled {
                deadline: Some(deadline),
            };
        }
        Ok(())
    }

    fn kill(&mut self, label: &str) -> io::Result<()> {
        let pid = self.child.id();
        self.signal(Signal::Kill).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("{label} {pid} SIGKILL failed: {error}"),
            )
        })
    }

    fn reap(&mut self) -> io::Result<()> {
        if self.state.exited() {
            return Ok(());
        }
        if let Some(status) = self.child.try_wait()? {
            let forced = self.state.killed();
            self.state = ProcessState::Exited { status, forced };
        }
        Ok(())
    }
}

impl Drop for OwnedProcess {
    fn drop(&mut self) {
        if self.state.exited() {
            return;
        }
        let _ = self.signal(Signal::Kill);
        if self.state.exited() {
            return;
        }
        match self.child.wait() {
            Ok(status) => {
                let forced = self.state.killed();
                self.state = ProcessState::Exited { status, forced };
            }
            Err(error) => diagnostic(&format!("owned child reap failed: {error}")),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum StopReply {
    #[default]
    NotExpected,
    Pending,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ReapReport {
    #[default]
    Pending,
    Reported,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum StdinState {
    #[default]
    Open,
    Closed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CleanupPhase {
    #[default]
    Running,
    Stopping {
        started_at: Instant,
    },
    Failed {
        started_at: Option<Instant>,
    },
}

impl CleanupPhase {
    fn started_at(self) -> Option<Instant> {
        match self {
            Self::Running => None,
            Self::Stopping { started_at } => Some(started_at),
            Self::Failed { started_at } => started_at,
        }
    }

    fn failed(self) -> bool {
        matches!(self, Self::Failed { .. })
    }

    fn stop(&mut self, now: Instant) {
        *self = match *self {
            Self::Running => Self::Stopping { started_at: now },
            Self::Stopping { started_at } => Self::Stopping { started_at },
            Self::Failed {
                started_at: Some(started_at),
            } => Self::Failed {
                started_at: Some(started_at),
            },
            Self::Failed { started_at: None } => Self::Failed {
                started_at: Some(now),
            },
        };
    }

    fn fail(&mut self) {
        *self = match *self {
            Self::Running => Self::Failed { started_at: None },
            Self::Stopping { started_at } => Self::Failed {
                started_at: Some(started_at),
            },
            Self::Failed { started_at } => Self::Failed { started_at },
        };
    }
}

enum ForceReason {
    Deadline,
    Watchdog,
    Error,
}

struct PendingControl {
    bytes: Vec<u8>,
    offset: usize,
    deadline: Instant,
}

impl PendingControl {
    fn remaining(&self) -> &[u8] {
        &self.bytes[self.offset..]
    }

    fn advance(&mut self, count: usize) -> bool {
        self.offset = self.offset.saturating_add(count).min(self.bytes.len());
        self.offset == self.bytes.len()
    }
}

struct Viewer {
    process: OwnedProcess,
    token: ViewerToken,
    stop_reply: StopReply,
    reap: ReapReport,
}

struct Owner {
    queue: Queue,
    broker: UnixStream,
    broker_frame: [u8; REQUEST_BYTES],
    broker_filled: usize,
    viewer: Option<Viewer>,
    worker: OwnedProcess,
    worker_input: Option<ChildStdin>,
    control_input: Vec<u8>,
    pending: Option<PendingControl>,
    stdin: StdinState,
    next_token: u64,
    phase: CleanupPhase,
}

fn diagnostic(message: &str) {
    let bytes = format!("native_cleanup: {message}\n");
    let _ = io::stderr().write_all(&bytes.as_bytes()[..bytes.len().min(1024)]);
}

impl Owner {
    fn interrupt_viewer(&mut self, now: Instant) -> io::Result<()> {
        let Some(viewer) = self.viewer.as_mut() else {
            return Ok(());
        };
        if !matches!(viewer.process.state, ProcessState::Running) {
            return Ok(());
        }
        viewer.process.interrupt(now + VIEWER_STOP_GRACE)?;
        Ok(())
    }

    fn kill_viewer(&mut self) -> io::Result<bool> {
        let Some(viewer) = self.viewer.as_mut() else {
            return Ok(false);
        };
        viewer.process.reap()?;
        if viewer.process.state.exited() || !viewer.process.state.alive() {
            return Ok(false);
        }
        viewer.process.kill("viewer")?;
        Ok(true)
    }

    fn force(&mut self, reason: ForceReason) -> io::Result<()> {
        self.phase.fail();
        let viewer_error = if let Some(viewer) = self.viewer.as_mut() {
            viewer.process.kill("viewer").err()
        } else {
            None
        };
        let worker_error = self.worker.kill("worker").err();
        match reason {
            ForceReason::Deadline => diagnostic(
                "cleanup deadline exceeded; forced termination is not finalization; pending recordings remain incomplete or unconfirmed",
            ),
            ForceReason::Watchdog => diagnostic(
                "watchdog requested cleanup escalation; forced termination is not finalization",
            ),
            ForceReason::Error => {
                diagnostic("cleanup owner failed; forced termination is not finalization")
            }
        }
        match viewer_error.or(worker_error) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn deadlines(&mut self, now: Instant) -> io::Result<Option<Duration>> {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| now >= pending.deadline)
        {
            self.pending = None;
            self.worker_input.take();
            self.stdin = StdinState::Closed;
            self.phase.fail();
            self.phase.stop(now);
            self.worker.signal(Signal::Interrupt)?;
            diagnostic("capture control delivery stalled; cleanup requested");
        }
        if let Some(start) = self.phase.started_at() {
            if now >= start + VIEWER_INTERRUPT_AT {
                self.interrupt_viewer(now)?;
            }
            if now >= start + VIEWER_KILL_AT && self.kill_viewer()? {
                self.phase.fail();
            }
            if now >= start + CLEANUP_BUDGET && self.worker.state.alive() {
                self.force(ForceReason::Deadline)?;
            }
        }
        if self
            .viewer
            .as_ref()
            .and_then(|viewer| viewer.process.state.deadline())
            .is_some_and(|deadline| now >= deadline)
            && self.kill_viewer()?
        {
            self.phase.fail();
        }
        let mut next = self
            .viewer
            .as_ref()
            .and_then(|viewer| viewer.process.state.deadline());
        if let Some(pending) = &self.pending {
            next = Some(next.map_or(pending.deadline, |previous| previous.min(pending.deadline)));
        }
        if let Some(start) = self.phase.started_at() {
            let viewer_running = self
                .viewer
                .as_ref()
                .is_some_and(|viewer| matches!(viewer.process.state, ProcessState::Running));
            let viewer_alive = self
                .viewer
                .as_ref()
                .is_some_and(|viewer| viewer.process.state.alive());
            for (enabled, duration) in [
                (viewer_running, VIEWER_INTERRUPT_AT),
                (viewer_alive, VIEWER_KILL_AT),
                (self.worker.state.alive(), CLEANUP_BUDGET),
            ] {
                if enabled {
                    let deadline = start + duration;
                    next = Some(next.map_or(deadline, |previous| previous.min(deadline)));
                }
            }
        }
        Ok(next.map(|deadline| deadline.saturating_duration_since(now)))
    }

    fn reply(&mut self, bytes: [u8; REQUEST_BYTES]) -> io::Result<()> {
        match self.broker.write(&bytes) {
            Ok(REQUEST_BYTES) => Ok(()),
            Ok(_) => Err(io::Error::other("cleanup broker reply was partial")),
            Err(error) => Err(error),
        }
    }

    fn rpc(&mut self, make_viewer: &impl Fn(u16) -> Command) -> io::Result<()> {
        let remaining = REQUEST_BYTES - self.broker_filled;
        match self
            .broker
            .read(&mut self.broker_frame[self.broker_filled..])
        {
            Ok(0) => {
                self.queue.register(Event::descriptor(
                    self.broker.as_raw_fd(),
                    EventFilter::Read,
                    EventFlags::DELETE,
                    EventFflags::NONE,
                )?)?;
                self.phase.stop(Instant::now());
                return Ok(());
            }
            Ok(count) => self.broker_filled += count.min(remaining),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) => return Err(error),
        }
        if self.broker_filled != REQUEST_BYTES {
            return Ok(());
        }
        let frame = self.broker_frame;
        self.broker_filled = 0;
        let request = match BrokerRequest::decode(&frame) {
            Ok(request) => request,
            Err(BrokerCodecError::UnknownOperation(operation)) => {
                diagnostic(&format!("unknown cleanup broker operation: {operation}"));
                return self.reply(BeginCleanupReply::Rejected.encode());
            }
        };
        match request {
            BrokerRequest::BeginCleanup => {
                self.phase.stop(Instant::now());
                self.reply(BeginCleanupReply::Accepted.encode())
            }
            BrokerRequest::StartViewer => {
                if self.phase.started_at().is_some()
                    || self.viewer.as_ref().is_some_and(|viewer| {
                        !viewer.process.state.exited() || viewer.stop_reply == StopReply::Pending
                    })
                {
                    return self.reply(StartViewerReply::Rejected.encode());
                }
                let reservation = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
                let port = reservation.local_addr()?.port();
                let mut command = make_viewer(port);
                command
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                prepare_child(&mut command, None);
                drop(reservation);
                let process = match OwnedProcess::spawn(&mut command, &self.queue) {
                    Ok(process) => process,
                    Err(error) => {
                        diagnostic(&format!("cannot spawn owned viewer: {error}"));
                        return self.reply(StartViewerReply::Rejected.encode());
                    }
                };
                self.next_token = self
                    .next_token
                    .checked_add(1)
                    .ok_or_else(|| io::Error::other("viewer ownership generation exhausted"))?;
                let token = ViewerToken::new(self.next_token)
                    .ok_or_else(|| io::Error::other("viewer ownership token is invalid"))?;
                self.viewer = Some(Viewer {
                    process,
                    token,
                    stop_reply: StopReply::NotExpected,
                    reap: ReapReport::Pending,
                });
                self.reply((StartViewerReply::Started { token, port }).encode())
            }
            BrokerRequest::ViewerStatus { token } => {
                let Some(viewer) = self.viewer.as_mut().filter(|viewer| viewer.token == token)
                else {
                    return self.reply(ViewerStatusReply::Rejected.encode());
                };
                viewer.process.reap()?;
                let reply = if viewer.process.state.exited() {
                    ViewerStatusReply::Exited
                } else {
                    ViewerStatusReply::Running
                };
                self.reply(reply.encode())
            }
            BrokerRequest::StopViewer { token } => {
                let Some(viewer) = self.viewer.as_mut().filter(|viewer| viewer.token == token)
                else {
                    return self.reply(StopViewerReply::Rejected.encode());
                };
                viewer.process.reap()?;
                if viewer.process.state.exited() {
                    let reply = if viewer.process.state.killed() {
                        StopViewerReply::Rejected
                    } else {
                        StopViewerReply::Stopped
                    };
                    return self.reply(reply.encode());
                }
                viewer.stop_reply = StopReply::Pending;
                self.interrupt_viewer(Instant::now())
            }
        }
    }

    fn reap(&mut self) -> io::Result<()> {
        self.worker.reap()?;
        let mut viewer_reply = None;
        if let Some(viewer) = self.viewer.as_mut() {
            viewer.process.reap()?;
            if viewer.process.state.exited() && viewer.reap == ReapReport::Pending {
                viewer.reap = ReapReport::Reported;
                diagnostic(&format!(
                    "owned viewer reaped; pid={}; forced={}",
                    viewer.process.child.id(),
                    viewer.process.state.killed()
                ));
            }
            if viewer.process.state.exited() && viewer.stop_reply == StopReply::Pending {
                viewer.stop_reply = StopReply::NotExpected;
                viewer_reply = Some(viewer.process.state.killed());
            }
        }
        if let Some(forced) = viewer_reply {
            let reply = if forced {
                StopViewerReply::Rejected
            } else {
                StopViewerReply::Stopped
            };
            self.reply(reply.encode())?;
        }
        if self.worker.state.exited() {
            self.phase.stop(Instant::now());
            self.interrupt_viewer(Instant::now())?;
        }
        Ok(())
    }

    fn forward_input(&mut self, is_shutdown: fn(&[u8]) -> bool) -> io::Result<()> {
        if self.stdin == StdinState::Closed || self.pending.is_some() {
            return Ok(());
        }
        let required = if self.control_input.len() < 4 {
            4
        } else {
            let declared = fixed_u32(&self.control_input)?;
            usize::try_from(declared)
                .ok()
                .and_then(|value| value.checked_add(4))
                .ok_or_else(|| io::Error::other("invalid capture control packet length"))?
        };
        if required > MAX_PACKET || self.control_input.len() >= 4 && required < 12 {
            return Err(io::Error::other("invalid capture control packet length"));
        }
        let mut buffer = [0; 8192];
        let amount = (required - self.control_input.len()).min(buffer.len());
        let count = match read_descriptor(libc::STDIN_FILENO, &mut buffer[..amount]) {
            Ok(count) => count,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        if count == 0 {
            self.stdin = StdinState::Closed;
            self.worker_input.take();
            self.phase.stop(Instant::now());
            self.worker.signal(Signal::Interrupt)?;
            return Ok(());
        }
        self.control_input.extend_from_slice(&buffer[..count]);
        if self.control_input.len() == required && required > 4 {
            if is_shutdown(&self.control_input) {
                self.phase.stop(Instant::now());
            }
            self.pending = Some(PendingControl {
                bytes: std::mem::take(&mut self.control_input),
                offset: 0,
                deadline: Instant::now() + CONTROL_DELIVERY_BUDGET,
            });
        }
        Ok(())
    }

    fn write_control(&mut self) -> io::Result<()> {
        if !self
            .pending
            .as_ref()
            .is_some_and(|pending| !pending.remaining().is_empty())
        {
            self.pending = None;
            return Ok(());
        }
        let Some(input) = self.worker_input.as_mut() else {
            return Err(io::Error::other("capture control is closed"));
        };
        let Some(pending) = self.pending.as_mut() else {
            return Ok(());
        };
        let complete = match input.write(pending.remaining()) {
            Ok(0) => return Err(io::Error::other("capture control wrote no bytes")),
            Ok(count) => pending.advance(count),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) => return Err(error),
        };
        if complete {
            self.pending = None;
        }
        Ok(())
    }

    fn run(
        &mut self,
        make_viewer: impl Fn(u16) -> Command,
        is_shutdown: fn(&[u8]) -> bool,
    ) -> io::Result<ExitCode> {
        loop {
            self.reap()?;
            if let Some(status) = self.worker.state.exit_status()
                && self
                    .viewer
                    .as_ref()
                    .is_none_or(|viewer| viewer.process.state.exited())
            {
                diagnostic(&format!(
                    "owned children reaped; worker_status={status}; forced={}",
                    self.phase.failed()
                ));
                return Ok(if self.phase.failed() {
                    ExitCode::from(124)
                } else if status.success() {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::FAILURE
                });
            }
            let timeout = self.deadlines(Instant::now())?;
            let stdin_event = Event::descriptor(
                libc::STDIN_FILENO,
                EventFilter::Read,
                EventFlags::ADD
                    | if self.stdin == StdinState::Closed || self.pending.is_some() {
                        EventFlags::DISABLE
                    } else {
                        EventFlags::ENABLE
                    },
                EventFflags::NONE,
            )?;
            self.queue.register(stdin_event)?;
            if let Some(input) = self.worker_input.as_ref() {
                let write_event = Event::descriptor(
                    input.as_raw_fd(),
                    EventFilter::Write,
                    EventFlags::ADD
                        | if self.pending.is_some() {
                            EventFlags::ENABLE
                        } else {
                            EventFlags::DISABLE
                        },
                    EventFflags::NONE,
                )?;
                self.queue.register(write_event)?;
            }
            let mut events = [Event::empty(); 8];
            let count = match self.queue.wait(&mut events, timeout) {
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            let broker_ident = descriptor_ident(self.broker.as_raw_fd())?;
            let stdin_ident = descriptor_ident(libc::STDIN_FILENO)?;
            for event in &events[..count] {
                match event.filter() {
                    EventFilter::Signal => {
                        self.phase.stop(Instant::now());
                        if event.matched_signal() == Some(Signal::User1) {
                            self.force(ForceReason::Watchdog)?;
                        } else {
                            self.worker.signal(Signal::Interrupt)?;
                        }
                    }
                    EventFilter::Read => {
                        if event.ident() == broker_ident {
                            self.rpc(&make_viewer)?;
                        } else if event.ident() == stdin_ident {
                            self.forward_input(is_shutdown)?;
                        }
                    }
                    EventFilter::Write => {
                        self.write_control()?;
                    }
                    _ => {}
                }
            }
        }
    }
}

pub fn run(
    mut worker: Command,
    make_viewer: impl Fn(u16) -> Command,
    is_shutdown: fn(&[u8]) -> bool,
) -> ExitCode {
    let result = (|| {
        let queue = Queue::new()?;
        let _signals = Signals::new(&queue)?;
        set_nonblocking(libc::STDIN_FILENO, NonBlocking::Enabled)?;
        set_nonblocking(libc::STDERR_FILENO, NonBlocking::Enabled)?;
        let (broker, endpoint) = UnixStream::pair()?;
        broker.set_nonblocking(true)?;
        queue.register(Event::descriptor(
            broker.as_raw_fd(),
            EventFilter::Read,
            EventFlags::ADD,
            EventFflags::NONE,
        )?)?;
        worker.env(BROKER_FD, endpoint.as_raw_fd().to_string());
        worker
            .stdin(Stdio::piped())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        prepare_child(&mut worker, Some(endpoint.as_raw_fd()));
        let mut worker = OwnedProcess::spawn(&mut worker, &queue)?;
        drop(endpoint);
        let worker_input = worker
            .child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("missing worker control"))?;
        set_nonblocking(worker_input.as_raw_fd(), NonBlocking::Enabled)?;
        let mut owner = Owner {
            queue,
            broker,
            broker_frame: [0; REQUEST_BYTES],
            broker_filled: 0,
            worker,
            worker_input: Some(worker_input),
            control_input: Vec::new(),
            pending: None,
            stdin: StdinState::Open,
            viewer: None,
            next_token: 0,
            phase: CleanupPhase::Running,
        };
        match owner.run(make_viewer, is_shutdown) {
            Ok(code) => Ok(code),
            Err(error) => {
                diagnostic(&format!(
                    "owner failed: {error}; recording completion is unconfirmed"
                ));
                let _ = owner.force(ForceReason::Error);
                Err(error)
            }
        }
    })();
    result.unwrap_or_else(|error: io::Error| {
        diagnostic(&format!("cleanup owner error: {error}"));
        ExitCode::FAILURE
    })
}

static CLIENT: OnceLock<Result<Mutex<UnixStream>, String>> = OnceLock::new();

fn client() -> Result<&'static Mutex<UnixStream>, String> {
    CLIENT
        .get_or_init(|| {
            let fd = std::env::var(BROKER_FD)
                .map_err(|_| "native cleanup owner is missing".to_owned())?
                .parse::<RawFd>()
                .map_err(|_| "native cleanup owner descriptor is invalid".to_owned())?;
            if fd <= libc::STDERR_FILENO {
                return Err("native cleanup owner descriptor overlaps standard I/O".into());
            }
            let stream = take_inherited_unix_stream(fd).map_err(|error| error.to_string())?;
            stream
                .set_read_timeout(Some(Duration::from_secs(1)))
                .map_err(|error| error.to_string())?;
            stream
                .set_write_timeout(Some(Duration::from_secs(1)))
                .map_err(|error| error.to_string())?;
            Ok(Mutex::new(stream))
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn rejected_error() -> String {
    "native cleanup owner rejected the operation or forced viewer termination".into()
}

fn exchange(frame: [u8; REQUEST_BYTES]) -> Result<[u8; REQUEST_BYTES], String> {
    let mut stream = client()?
        .lock()
        .map_err(|_| "native cleanup broker poisoned")?;
    let mut bytes = frame;
    let result = stream
        .write_all(&bytes)
        .and_then(|()| stream.read_exact(&mut bytes));
    if let Err(error) = result {
        let _ = stream.shutdown(std::net::Shutdown::Both);
        return Err(format!("native cleanup broker failed: {error}"));
    }
    Ok(bytes)
}

pub fn require_owner() -> Result<(), String> {
    client().map(|_| ())
}

pub fn begin_cleanup() -> Result<(), String> {
    let bytes = exchange(BrokerRequest::BeginCleanup.encode())?;
    match BeginCleanupReply::decode(&bytes) {
        BeginCleanupReply::Accepted => Ok(()),
        BeginCleanupReply::Rejected => Err(rejected_error()),
    }
}

pub struct ViewerLease {
    token: ViewerToken,
    pub port: u16,
    state: LeaseState,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum LeaseState {
    #[default]
    Active,
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewerPresence {
    Running,
    Exited,
    Unknown(String),
}

impl ViewerLease {
    pub fn start() -> Result<Self, String> {
        let bytes = exchange(BrokerRequest::StartViewer.encode())?;
        match StartViewerReply::decode(&bytes).map_err(|error| error.to_string())? {
            StartViewerReply::Rejected => Err(rejected_error()),
            StartViewerReply::Started { token, port } => {
                if token.is_zero() || port == 0 {
                    return Err("invalid owned viewer lease".into());
                }
                Ok(Self {
                    token,
                    port,
                    state: LeaseState::Active,
                })
            }
        }
    }

    pub fn presence(&self) -> ViewerPresence {
        if self.state == LeaseState::Stopped {
            return ViewerPresence::Unknown("the owned viewer lease was already stopped".into());
        }
        let bytes = match exchange((BrokerRequest::ViewerStatus { token: self.token }).encode()) {
            Ok(bytes) => bytes,
            Err(error) => return ViewerPresence::Unknown(error),
        };
        match ViewerStatusReply::decode(&bytes) {
            ViewerStatusReply::Running => ViewerPresence::Running,
            ViewerStatusReply::Exited => ViewerPresence::Exited,
            ViewerStatusReply::Rejected => ViewerPresence::Unknown(rejected_error()),
        }
    }

    pub fn stop(&mut self) -> Result<(), String> {
        match self.state {
            LeaseState::Stopped => return Ok(()),
            LeaseState::Active => {}
        }
        let bytes = exchange((BrokerRequest::StopViewer { token: self.token }).encode())?;
        match StopViewerReply::decode(&bytes) {
            StopViewerReply::Stopped => {
                self.state = LeaseState::Stopped;
                Ok(())
            }
            StopViewerReply::Rejected => Err(rejected_error()),
        }
    }
}

impl Drop for ViewerLease {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[cfg(test)]
#[path = "native_cleanup_owner_tests.rs"]
mod tests;
