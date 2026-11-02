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

use crate::unix_lifecycle::{Kqueue as Queue, event, set_cloexec, set_nonblocking};

pub const CLEANUP_BUDGET: Duration = Duration::from_secs(4);
const VIEWER_INTERRUPT_AT: Duration = Duration::from_millis(2500);
const VIEWER_KILL_AT: Duration = Duration::from_secs(3);
const VIEWER_STOP_GRACE: Duration = Duration::from_millis(500);
const CONTROL_DELIVERY_BUDGET: Duration = Duration::from_millis(250);
const BROKER_FD: &str = "PROPHESEE_CLEANUP_BROKER_FD";
const MAX_PACKET: usize = 4 * 1024 * 1024 + 4;
const REQUEST_BYTES: usize = 16;
const START_VIEWER: u64 = 1;
const VIEWER_STATUS: u64 = 2;
const STOP_VIEWER: u64 = 3;
const BEGIN_CLEANUP: u64 = 4;
const RPC_FAILED: u64 = u64::MAX;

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
                set_cloexec(fd, false)?;
            }
            Ok(())
        });
    }
}

struct OwnedProcess {
    child: Child,
    status: Option<ExitStatus>,
    phase: ProcessPhase,
}

impl OwnedProcess {
    fn spawn(command: &mut Command, queue: &Queue) -> io::Result<Self> {
        let mut process = Self {
            child: command.spawn()?,
            status: None,
            phase: ProcessPhase::Running,
        };
        if let Err(error) = queue.register(
            process.child.id() as usize,
            libc::EVFILT_PROC,
            libc::EV_ADD | libc::EV_ONESHOT,
            libc::NOTE_EXIT,
        ) {
            process.reap()?;
            if process.status.is_none() {
                return Err(error);
            }
        }
        Ok(process)
    }

    fn signal(&mut self, signal: i32) -> io::Result<()> {
        self.reap()?;
        if self.status.is_some() {
            return Ok(());
        }
        if unsafe { libc::kill(-(self.child.id() as i32), signal) } < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EPERM) {
                self.reap()?;
                if self.status.is_some() {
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
            self.phase = ProcessPhase::Killed;
        } else if self.phase == ProcessPhase::Running {
            self.phase = ProcessPhase::Signalled { deadline: None };
        }
        Ok(())
    }

    fn reap(&mut self) -> io::Result<()> {
        if self.status.is_none() {
            self.status = self.child.try_wait()?;
        }
        if self.status.is_some() && !self.phase.exited() {
            self.phase = ProcessPhase::Exited {
                forced: self.phase.killed(),
            };
        }
        Ok(())
    }
}

impl Drop for OwnedProcess {
    fn drop(&mut self) {
        if self.status.is_none() {
            let _ = self.signal(libc::SIGKILL);
            match self.child.wait() {
                Ok(status) => self.status = Some(status),
                Err(error) => diagnostic(&format!("owned child reap failed: {error}")),
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ProcessPhase {
    #[default]
    Running,
    Signalled {
        deadline: Option<Instant>,
    },
    Killed,
    Exited {
        forced: bool,
    },
}

impl ProcessPhase {
    fn alive(self) -> bool {
        matches!(self, Self::Running | Self::Signalled { .. })
    }

    fn killed(self) -> bool {
        matches!(self, Self::Killed | Self::Exited { forced: true })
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

struct Viewer {
    process: OwnedProcess,
    token: u64,
    stop_reply: StopReply,
    reap: ReapReport,
}

struct Owner {
    queue: Queue,
    broker: UnixStream,
    broker_input: Vec<u8>,
    viewer: Option<Viewer>,
    worker: OwnedProcess,
    worker_input: Option<ChildStdin>,
    control_input: Vec<u8>,
    outbound: Vec<u8>,
    outbound_offset: usize,
    outbound_deadline: Option<Instant>,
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
        if viewer.process.status.is_some() || viewer.process.phase != ProcessPhase::Running {
            return Ok(());
        }
        viewer.process.signal(libc::SIGINT)?;
        viewer.process.phase = ProcessPhase::Signalled {
            deadline: Some(now + VIEWER_STOP_GRACE),
        };
        Ok(())
    }

    fn kill_viewer(&mut self) -> io::Result<bool> {
        let Some(viewer) = self.viewer.as_mut() else {
            return Ok(false);
        };
        viewer.process.reap()?;
        if viewer.process.status.is_some() || !viewer.process.phase.alive() {
            return Ok(false);
        }
        viewer.process.signal(libc::SIGKILL)?;
        Ok(true)
    }

    fn force(&mut self) -> io::Result<()> {
        self.phase.fail();
        let viewer_error = if let Some(viewer) = self.viewer.as_mut() {
            let pid = viewer.process.child.id();
            let result = viewer.process.signal(libc::SIGKILL).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("viewer pid {pid} SIGKILL failed: {error}"),
                )
            });
            result.err()
        } else {
            None
        };
        let worker_pid = self.worker.child.id();
        let worker_error = self.worker.signal(libc::SIGKILL).err().map(|error| {
            io::Error::new(
                error.kind(),
                format!("worker pid {worker_pid} SIGKILL failed: {error}"),
            )
        });
        diagnostic(
            "cleanup deadline exceeded; forced termination is not finalization; pending recordings remain incomplete or unconfirmed",
        );
        match viewer_error.or(worker_error) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn deadlines(&mut self, now: Instant) -> io::Result<Option<Duration>> {
        if self
            .outbound_deadline
            .is_some_and(|deadline| now >= deadline)
        {
            self.outbound_deadline = None;
            self.outbound.clear();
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
            if now >= start + CLEANUP_BUDGET && self.worker.phase.alive() {
                self.force()?;
            }
        }
        if self
            .viewer
            .as_ref()
            .and_then(|viewer| viewer.process.phase.deadline())
            .is_some_and(|deadline| now >= deadline)
            && self.kill_viewer()?
        {
            self.phase.fail();
        }
        let mut next = self
            .viewer
            .as_ref()
            .and_then(|viewer| viewer.process.phase.deadline());
        if let Some(deadline) = self.outbound_deadline {
            next = Some(next.map_or(deadline, |previous| previous.min(deadline)));
        }
        if let Some(start) = self.phase.started_at() {
            for (enabled, duration) in [
                (
                    self.viewer.as_ref().is_some_and(|viewer| {
                        viewer.process.status.is_none()
                            && viewer.process.phase == ProcessPhase::Running
                    }),
                    VIEWER_INTERRUPT_AT,
                ),
                (
                    self.viewer.as_ref().is_some_and(|viewer| {
                        viewer.process.status.is_none() && viewer.process.phase.alive()
                    }),
                    VIEWER_KILL_AT,
                ),
                (self.worker.phase.alive(), CLEANUP_BUDGET),
            ] {
                if enabled {
                    let deadline = start + duration;
                    next = Some(next.map_or(deadline, |previous| previous.min(deadline)));
                }
            }
        }
        Ok(next.map(|deadline| deadline.saturating_duration_since(now)))
    }

    fn reply(&mut self, first: u64, second: u64) -> io::Result<()> {
        let mut bytes = [0; REQUEST_BYTES];
        bytes[..8].copy_from_slice(&first.to_le_bytes());
        bytes[8..].copy_from_slice(&second.to_le_bytes());
        match self.broker.write(&bytes) {
            Ok(REQUEST_BYTES) => Ok(()),
            Ok(_) => Err(io::Error::other("cleanup broker reply was partial")),
            Err(error) => Err(error),
        }
    }

    fn rpc(&mut self, make_viewer: &impl Fn(u16) -> Command) -> io::Result<()> {
        let mut bytes = [0; REQUEST_BYTES];
        let remaining = REQUEST_BYTES - self.broker_input.len();
        match self.broker.read(&mut bytes[..remaining]) {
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
            Ok(count) => self.broker_input.extend_from_slice(&bytes[..count]),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) => return Err(error),
        }
        if self.broker_input.len() != REQUEST_BYTES {
            return Ok(());
        }
        let operation = u64::from_le_bytes(self.broker_input[..8].try_into().unwrap());
        let token = u64::from_le_bytes(self.broker_input[8..].try_into().unwrap());
        self.broker_input.clear();
        match operation {
            BEGIN_CLEANUP => {
                self.phase.stop(Instant::now());
                self.reply(0, 0)
            }
            START_VIEWER => {
                if self.phase.started_at().is_some()
                    || self.viewer.as_ref().is_some_and(|viewer| {
                        viewer.process.status.is_none() || viewer.stop_reply == StopReply::Pending
                    })
                {
                    return self.reply(RPC_FAILED, 0);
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
                        return self.reply(RPC_FAILED, 0);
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
                self.reply(self.next_token, u64::from(port))
            }
            VIEWER_STATUS | STOP_VIEWER => {
                let Some(viewer) = self.viewer.as_mut().filter(|viewer| viewer.token == token)
                else {
                    return self.reply(RPC_FAILED, 0);
                };
                viewer.process.reap()?;
                if operation == VIEWER_STATUS {
                    let exited = u64::from(viewer.process.status.is_some());
                    return self.reply(exited, 0);
                }
                if viewer.process.status.is_some() {
                    let forced = viewer.process.phase.killed();
                    return self.reply(if forced { RPC_FAILED } else { 0 }, 0);
                }
                viewer.stop_reply = StopReply::Pending;
                self.interrupt_viewer(Instant::now())
            }
            _ => self.reply(RPC_FAILED, 0),
        }
    }

    fn reap(&mut self) -> io::Result<()> {
        self.worker.reap()?;
        let mut viewer_reply = None;
        if let Some(viewer) = self.viewer.as_mut() {
            viewer.process.reap()?;
            if viewer.process.status.is_some() && viewer.reap == ReapReport::Pending {
                viewer.reap = ReapReport::Reported;
                diagnostic(&format!(
                    "owned viewer reaped; pid={}; forced={}",
                    viewer.process.child.id(),
                    viewer.process.phase.killed()
                ));
            }
            if viewer.process.status.is_some() && viewer.stop_reply == StopReply::Pending {
                viewer.stop_reply = StopReply::NotExpected;
                viewer_reply = Some(viewer.process.phase.killed());
            }
        }
        if let Some(forced) = viewer_reply {
            self.reply(if forced { RPC_FAILED } else { 0 }, 0)?;
        }
        if self.worker.phase.exited() {
            self.phase.stop(Instant::now());
            self.interrupt_viewer(Instant::now())?;
        }
        Ok(())
    }

    fn forward_input(&mut self, is_shutdown: fn(&[u8]) -> bool) -> io::Result<()> {
        if self.stdin == StdinState::Closed || !self.outbound.is_empty() {
            return Ok(());
        }
        let required = if self.control_input.len() < 4 {
            4
        } else {
            u32::from_le_bytes(self.control_input[..4].try_into().unwrap()) as usize + 4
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
            self.outbound = std::mem::take(&mut self.control_input);
            self.outbound_offset = 0;
            self.outbound_deadline = Some(Instant::now() + CONTROL_DELIVERY_BUDGET);
        }
        Ok(())
    }

    fn write_control(&mut self) -> io::Result<()> {
        if self.outbound.is_empty() {
            return Ok(());
        }
        let Some(input) = self.worker_input.as_mut() else {
            return Err(io::Error::other("capture control is closed"));
        };
        match input.write(&self.outbound[self.outbound_offset..]) {
            Ok(0) => return Err(io::Error::other("capture control wrote no bytes")),
            Ok(count) => self.outbound_offset += count,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) => return Err(error),
        }
        if self.outbound_offset == self.outbound.len() {
            self.outbound.clear();
            self.outbound_offset = 0;
            self.outbound_deadline = None;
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
            if let Some(status) = self.worker.status
                && self
                    .viewer
                    .as_ref()
                    .is_none_or(|viewer| viewer.process.status.is_some())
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
                    | if self.stdin == StdinState::Closed || !self.outbound.is_empty() {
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
                        | if self.outbound.is_empty() {
                            libc::EV_DISABLE
                        } else {
                            libc::EV_ENABLE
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
                        self.force()?;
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
            broker_input: Vec::with_capacity(REQUEST_BYTES),
            worker,
            worker_input: Some(worker_input),
            control_input: Vec::new(),
            outbound: Vec::new(),
            outbound_offset: 0,
            outbound_deadline: None,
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
                let _ = owner.force();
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
            set_cloexec(fd, true).map_err(|error| error.to_string())?;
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

fn request(operation: u64, token: u64) -> Result<(u64, u64), String> {
    let mut stream = client()?
        .lock()
        .map_err(|_| "native cleanup broker poisoned")?;
    let mut bytes = [0; REQUEST_BYTES];
    bytes[..8].copy_from_slice(&operation.to_le_bytes());
    bytes[8..].copy_from_slice(&token.to_le_bytes());
    let result = stream
        .write_all(&bytes)
        .and_then(|()| stream.read_exact(&mut bytes));
    if let Err(error) = result {
        let _ = stream.shutdown(std::net::Shutdown::Both);
        return Err(format!("native cleanup broker failed: {error}"));
    }
    let first = u64::from_le_bytes(bytes[..8].try_into().unwrap());
    let second = u64::from_le_bytes(bytes[8..].try_into().unwrap());
    if first == RPC_FAILED {
        return Err(
            "native cleanup owner rejected the operation or forced viewer termination".into(),
        );
    }
    Ok((first, second))
}

pub fn require_owner() -> Result<(), String> {
    client().map(|_| ())
}

pub fn begin_cleanup() -> Result<(), String> {
    request(BEGIN_CLEANUP, 0).map(|_| ())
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
        let (token, port) = request(START_VIEWER, 0)?;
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
        match request(VIEWER_STATUS, self.token) {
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
        request(STOP_VIEWER, self.token)?;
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
