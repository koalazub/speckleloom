use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener},
    os::{
        fd::{AsRawFd, FromRawFd, RawFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    process::{Child, ChildStdin, Command, ExitCode, ExitStatus, Stdio},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use crate::unix_lifecycle::{CloseOnExec, Kqueue as Queue, event, set_cloexec, set_nonblocking};

pub const CLEANUP_BUDGET: Duration = Duration::from_secs(4);
const VIEWER_INTERRUPT_AT: Duration = Duration::from_millis(2500);
const VIEWER_KILL_AT: Duration = Duration::from_secs(3);
const VIEWER_STOP_GRACE: Duration = Duration::from_millis(500);
const CONTROL_DELIVERY_BUDGET: Duration = Duration::from_millis(250);
const BROKER_FD: &str = "PROPHESEE_CLEANUP_BROKER_FD";
const MAX_PACKET: usize = 4 * 1024 * 1024 + 4;
const REQUEST_BYTES: usize = 16;
const RPC_FAILED: u64 = u64::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BrokerRequest {
    BeginCleanup,
    StartViewer,
    ViewerStatus { token: u64 },
    StopViewer { token: u64 },
}

impl BrokerRequest {
    fn operation(self) -> u64 {
        match self {
            Self::StartViewer => 1,
            Self::ViewerStatus { .. } => 2,
            Self::StopViewer { .. } => 3,
            Self::BeginCleanup => 4,
        }
    }

    fn token(self) -> u64 {
        match self {
            Self::ViewerStatus { token } | Self::StopViewer { token } => token,
            Self::BeginCleanup | Self::StartViewer => 0,
        }
    }

    fn encode(self) -> [u8; REQUEST_BYTES] {
        encode_frame(self.operation(), self.token())
    }

    fn decode(bytes: &[u8; REQUEST_BYTES]) -> Result<Self, BrokerCodecError> {
        let (operation, token) = decode_frame(bytes);
        match operation {
            1 => Ok(Self::StartViewer),
            2 => Ok(Self::ViewerStatus { token }),
            3 => Ok(Self::StopViewer { token }),
            4 => Ok(Self::BeginCleanup),
            other => Err(BrokerCodecError::UnknownOperation(other)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BrokerReply {
    Accepted { first: u64, second: u64 },
    Rejected,
}

impl BrokerReply {
    fn encode(self) -> [u8; REQUEST_BYTES] {
        match self {
            Self::Accepted { first, second } => encode_frame(first, second),
            Self::Rejected => encode_frame(RPC_FAILED, 0),
        }
    }

    fn decode(bytes: &[u8; REQUEST_BYTES]) -> Self {
        let (first, second) = decode_frame(bytes);
        if first == RPC_FAILED {
            Self::Rejected
        } else {
            Self::Accepted { first, second }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BrokerCodecError {
    UnknownOperation(u64),
}

fn encode_frame(first: u64, second: u64) -> [u8; REQUEST_BYTES] {
    let mut bytes = [0; REQUEST_BYTES];
    bytes[..8].copy_from_slice(&first.to_le_bytes());
    bytes[8..].copy_from_slice(&second.to_le_bytes());
    bytes
}

fn decode_frame(bytes: &[u8; REQUEST_BYTES]) -> (u64, u64) {
    let mut first = [0; 8];
    let mut second = [0; 8];
    first.copy_from_slice(&bytes[..8]);
    second.copy_from_slice(&bytes[8..]);
    (u64::from_le_bytes(first), u64::from_le_bytes(second))
}

fn fixed_u32(bytes: &[u8]) -> Result<u32, io::Error> {
    let mut array = [0; 4];
    let source = bytes
        .get(..4)
        .ok_or_else(|| io::Error::other("capture control header is truncated"))?;
    array.copy_from_slice(source);
    Ok(u32::from_le_bytes(array))
}

struct Signals(Vec<(i32, libc::sigaction)>);

impl Signals {
    fn new(queue: &Queue) -> io::Result<Self> {
        let mut signals = Self(Vec::new());
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGUSR1] {
            let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
            let mut previous: libc::sigaction = unsafe { std::mem::zeroed() };
            action.sa_sigaction = libc::SIG_IGN;
            if unsafe { libc::sigaction(signal, &action, &mut previous) } < 0 {
                return Err(io::Error::last_os_error());
            }
            signals.0.push((signal, previous));
            queue.register(signal as usize, libc::EVFILT_SIGNAL, libc::EV_ADD, 0)?;
        }
        Ok(signals)
    }
}

impl Drop for Signals {
    fn drop(&mut self) {
        for (signal, previous) in &self.0 {
            unsafe { libc::sigaction(*signal, previous, std::ptr::null_mut()) };
        }
    }
}

fn prepare_child(command: &mut Command, inherited: Option<RawFd>) {
    command.process_group(0);
    unsafe {
        command.pre_exec(move || {
            for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGUSR1] {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = libc::SIG_DFL;
                if libc::sigaction(signal, &action, std::ptr::null_mut()) < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            if let Some(fd) = inherited {
                set_cloexec(fd, CloseOnExec::Disabled)?;
            }
            Ok(())
        });
    }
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
            child: command.spawn()?,
            state: ProcessState::Running,
        };
        if let Err(error) = queue.register(
            process.child.id() as usize,
            libc::EVFILT_PROC,
            libc::EV_ADD | libc::EV_ONESHOT,
            libc::NOTE_EXIT,
        ) {
            process.reap()?;
            if !process.state.exited() {
                return Err(error);
            }
        }
        Ok(process)
    }

    fn signal(&mut self, signal: i32) -> io::Result<()> {
        self.reap()?;
        if self.state.exited() {
            return Ok(());
        }
        if unsafe { libc::kill(-(self.child.id() as i32), signal) } < 0 {
            let error = io::Error::last_os_error();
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
                        "kill({signal}) process group {} failed: {error}",
                        self.child.id()
                    ),
                ));
            }
        }
        if signal == libc::SIGKILL {
            if !self.state.exited() {
                self.state = ProcessState::Killed;
            }
        } else if matches!(self.state, ProcessState::Running) {
            self.state = ProcessState::Signalled { deadline: None };
        }
        Ok(())
    }

    fn interrupt(&mut self, deadline: Instant) -> io::Result<()> {
        self.signal(libc::SIGINT)?;
        if self.state.alive() {
            self.state = ProcessState::Signalled {
                deadline: Some(deadline),
            };
        }
        Ok(())
    }

    fn kill(&mut self, label: &str) -> io::Result<()> {
        let pid = self.child.id();
        self.signal(libc::SIGKILL).map_err(|error| {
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
        let _ = self.signal(libc::SIGKILL);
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
    token: u64,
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
            self.worker.signal(libc::SIGINT)?;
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

    fn reply(&mut self, reply: BrokerReply) -> io::Result<()> {
        let bytes = reply.encode();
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
                self.queue.register(
                    self.broker.as_raw_fd() as usize,
                    libc::EVFILT_READ,
                    libc::EV_DELETE,
                    0,
                )?;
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
                return self.reply(BrokerReply::Rejected);
            }
        };
        match request {
            BrokerRequest::BeginCleanup => {
                self.phase.stop(Instant::now());
                self.reply(BrokerReply::Accepted {
                    first: 0,
                    second: 0,
                })
            }
            BrokerRequest::StartViewer => {
                if self.phase.started_at().is_some()
                    || self.viewer.as_ref().is_some_and(|viewer| {
                        !viewer.process.state.exited() || viewer.stop_reply == StopReply::Pending
                    })
                {
                    return self.reply(BrokerReply::Rejected);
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
                        return self.reply(BrokerReply::Rejected);
                    }
                };
                self.next_token = self
                    .next_token
                    .checked_add(1)
                    .ok_or_else(|| io::Error::other("viewer ownership generation exhausted"))?;
                self.viewer = Some(Viewer {
                    process,
                    token: self.next_token,
                    stop_reply: StopReply::NotExpected,
                    reap: ReapReport::Pending,
                });
                self.reply(BrokerReply::Accepted {
                    first: self.next_token,
                    second: u64::from(port),
                })
            }
            BrokerRequest::ViewerStatus { token } | BrokerRequest::StopViewer { token } => {
                let Some(viewer) = self.viewer.as_mut().filter(|viewer| viewer.token == token)
                else {
                    return self.reply(BrokerReply::Rejected);
                };
                viewer.process.reap()?;
                if matches!(request, BrokerRequest::ViewerStatus { .. }) {
                    let exited = u64::from(viewer.process.state.exited());
                    return self.reply(BrokerReply::Accepted {
                        first: exited,
                        second: 0,
                    });
                }
                if viewer.process.state.exited() {
                    let forced = viewer.process.state.killed();
                    return self.reply(if forced {
                        BrokerReply::Rejected
                    } else {
                        BrokerReply::Accepted {
                            first: 0,
                            second: 0,
                        }
                    });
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
            self.reply(if forced {
                BrokerReply::Rejected
            } else {
                BrokerReply::Accepted {
                    first: 0,
                    second: 0,
                }
            })?;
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
        let count = unsafe { libc::read(libc::STDIN_FILENO, buffer.as_mut_ptr().cast(), amount) };
        if count < 0 {
            let error = io::Error::last_os_error();
            return if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) {
                Ok(())
            } else {
                Err(error)
            };
        }
        if count == 0 {
            self.stdin = StdinState::Closed;
            self.worker_input.take();
            self.phase.stop(Instant::now());
            self.worker.signal(libc::SIGINT)?;
            return Ok(());
        }
        self.control_input
            .extend_from_slice(&buffer[..count as usize]);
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
            self.queue.register(
                libc::STDIN_FILENO as usize,
                libc::EVFILT_READ,
                libc::EV_ADD
                    | if self.stdin == StdinState::Closed || self.pending.is_some() {
                        libc::EV_DISABLE
                    } else {
                        libc::EV_ENABLE
                    },
                0,
            )?;
            if let Some(input) = self.worker_input.as_ref() {
                self.queue.register(
                    input.as_raw_fd() as usize,
                    libc::EVFILT_WRITE,
                    libc::EV_ADD
                        | if self.pending.is_some() {
                            libc::EV_ENABLE
                        } else {
                            libc::EV_DISABLE
                        },
                    0,
                )?;
            }
            let mut events = [event(0, 0, 0, 0); 8];
            let count = match self.queue.wait(&mut events, timeout) {
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            for event in &events[..count] {
                if event.filter == libc::EVFILT_SIGNAL {
                    self.phase.stop(Instant::now());
                    if event.ident == libc::SIGUSR1 as usize {
                        self.force(ForceReason::Watchdog)?;
                    } else {
                        self.worker.signal(libc::SIGINT)?;
                    }
                } else if event.filter == libc::EVFILT_READ {
                    if event.ident == self.broker.as_raw_fd() as usize {
                        self.rpc(&make_viewer)?;
                    } else if event.ident == libc::STDIN_FILENO as usize {
                        self.forward_input(is_shutdown)?;
                    }
                } else if event.filter == libc::EVFILT_WRITE {
                    self.write_control()?;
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
        set_nonblocking(libc::STDIN_FILENO)?;
        set_nonblocking(libc::STDERR_FILENO)?;
        let (broker, endpoint) = UnixStream::pair()?;
        broker.set_nonblocking(true)?;
        queue.register(
            broker.as_raw_fd() as usize,
            libc::EVFILT_READ,
            libc::EV_ADD,
            0,
        )?;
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
        set_nonblocking(worker_input.as_raw_fd())?;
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
            set_cloexec(fd, CloseOnExec::Enabled).map_err(|error| error.to_string())?;
            let stream = unsafe { UnixStream::from_raw_fd(fd) };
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

fn request(request: BrokerRequest) -> Result<(u64, u64), String> {
    let mut stream = client()?
        .lock()
        .map_err(|_| "native cleanup broker poisoned")?;
    let mut bytes = request.encode();
    let result = stream
        .write_all(&bytes)
        .and_then(|()| stream.read_exact(&mut bytes));
    if let Err(error) = result {
        let _ = stream.shutdown(std::net::Shutdown::Both);
        return Err(format!("native cleanup broker failed: {error}"));
    }
    match BrokerReply::decode(&bytes) {
        BrokerReply::Rejected => {
            Err("native cleanup owner rejected the operation or forced viewer termination".into())
        }
        BrokerReply::Accepted { first, second } => Ok((first, second)),
    }
}

pub fn require_owner() -> Result<(), String> {
    client().map(|_| ())
}

pub fn begin_cleanup() -> Result<(), String> {
    request(BrokerRequest::BeginCleanup).map(|_| ())
}

pub struct ViewerLease {
    token: u64,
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
        let (token, port) = request(BrokerRequest::StartViewer)?;
        let port = u16::try_from(port).map_err(|_| "invalid owned viewer port")?;
        if token == 0 || port == 0 {
            return Err("invalid owned viewer lease".into());
        }
        Ok(Self {
            token,
            port,
            state: LeaseState::Active,
        })
    }

    pub fn presence(&self) -> ViewerPresence {
        if self.state == LeaseState::Stopped {
            return ViewerPresence::Unknown("the owned viewer lease was already stopped".into());
        }
        match request(BrokerRequest::ViewerStatus { token: self.token }) {
            Ok((0, _)) => ViewerPresence::Running,
            Ok(_) => ViewerPresence::Exited,
            Err(error) => ViewerPresence::Unknown(error),
        }
    }

    pub fn stop(&mut self) -> Result<(), String> {
        match self.state {
            LeaseState::Stopped => return Ok(()),
            LeaseState::Active => {}
        }
        request(BrokerRequest::StopViewer { token: self.token })?;
        self.state = LeaseState::Stopped;
        Ok(())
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
