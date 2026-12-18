use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener},
    os::{
        fd::{AsRawFd, RawFd},
        unix::{net::UnixStream, process::ExitStatusExt},
    },
    process::{Child, ChildStdin, Command, ExitCode, Stdio},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use supervisor_core::{
    BeginCleanupReply, BROKER_REQUEST_BYTES, BrokerFrameReader, BrokerOwner, BrokerOwnerEffect,
    BrokerOwnerError, BrokerOwnerEvent, BrokerRequest, CONTROL_READ_CHUNK_BYTES, LeasePresence,
    Pid, ProcessExit, PRODUCTION_BROKER_POLICY, Signal as CoreSignal, StartViewerReply,
    StopViewerReply, ViewerLeaseCore, ViewerLeaseError, ViewerStatusReply,
};

use crate::unix_lifecycle::{
    Event, EventFflags, EventFilter, EventFlags, Kqueue as Queue, NonBlocking, ProcessGroupId,
    descriptor_ident, prepare_child_command, read_descriptor, set_nonblocking,
    signal_process_group,
    signals::{self, InstalledSignal, Signal},
    spawn_in_new_process_group, take_inherited_unix_stream,
};

pub const CLEANUP_BUDGET: Duration =
    Duration::from_secs(PRODUCTION_BROKER_POLICY.cleanup_budget_ns / 1_000_000_000);
const BROKER_FD: &str = "PROPHESEE_CLEANUP_BROKER_FD";
static RESET_SIGNALS: [Signal; 3] = [Signal::Interrupt, Signal::Terminate, Signal::User1];

fn diagnostic(message: &str) {
    let bytes = format!("native_cleanup: {message}\n");
    let _ = io::stderr().write_all(&bytes.as_bytes()[..bytes.len().min(1024)]);
}

fn owner_error(error: BrokerOwnerError) -> io::Error {
    io::Error::other(error.to_string())
}

fn process_exit(status: std::process::ExitStatus) -> ProcessExit {
    match status.code() {
        Some(code) => ProcessExit::Code(code),
        None => ProcessExit::Signal(status.signal().unwrap_or(0)),
    }
}

fn core_signal_to_os(signal: CoreSignal) -> Signal {
    match signal {
        CoreSignal::Interrupt => Signal::Interrupt,
        CoreSignal::Kill => Signal::Kill,
        CoreSignal::User1 => Signal::User1,
    }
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

enum SignalDelivery {
    Sent,
    Exited(std::process::ExitStatus),
}

struct OwnedProcess {
    child: Child,
    reaped: bool,
}

impl OwnedProcess {
    fn spawn(
        command: &mut Command,
        queue: &Queue,
    ) -> io::Result<(Self, Option<std::process::ExitStatus>)> {
        let child = spawn_in_new_process_group(command)?;
        let mut process = Self {
            child,
            reaped: false,
        };
        let registration = Event::process(
            process.child.id(),
            EventFlags::ADD | EventFlags::ONESHOT,
            EventFflags::EXIT,
        )
        .and_then(|event| queue.register(event));
        if let Err(error) = registration {
            match process.child.try_wait() {
                Ok(Some(status)) => {
                    process.reaped = true;
                    return Ok((process, Some(status)));
                }
                Ok(None) => return Err(error),
                Err(wait_error) => return Err(wait_error),
            }
        }
        Ok((process, None))
    }

    fn id(&self) -> u32 {
        self.child.id()
    }

    fn try_wait_exit(&mut self) -> io::Result<Option<std::process::ExitStatus>> {
        if self.reaped {
            return Ok(None);
        }
        match self.child.try_wait()? {
            Some(status) => {
                self.reaped = true;
                Ok(Some(status))
            }
            None => Ok(None),
        }
    }

    fn send_signal_raw(&mut self, signal: Signal) -> io::Result<SignalDelivery> {
        let pid = self.child.id();
        let group = ProcessGroupId::from_child_id(pid).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "kill({}) process group {pid} failed: {error}",
                    signal.number()
                ),
            )
        })?;
        if let Err(error) = signal_process_group(group, signal) {
            if error.raw_os_error() == Some(libc::EPERM) {
                if let Some(status) = self.child.try_wait()? {
                    self.reaped = true;
                    return Ok(SignalDelivery::Exited(status));
                }
            }
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(io::Error::new(
                    error.kind(),
                    format!(
                        "kill({}) process group {pid} failed: {error}",
                        signal.number()
                    ),
                ));
            }
        }
        Ok(SignalDelivery::Sent)
    }

    fn kill_with_label(&mut self, label: &str) -> io::Result<SignalDelivery> {
        let pid = self.child.id();
        self.send_signal_raw(Signal::Kill).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("{label} {pid} SIGKILL failed: {error}"),
            )
        })
    }

    fn terminate_for_drop(&mut self) {
        if self.reaped {
            return;
        }
        let _ = self.send_signal_raw(Signal::Kill);
        if self.reaped {
            return;
        }
        let _ = self.child.wait();
        self.reaped = true;
    }
}

impl Drop for OwnedProcess {
    fn drop(&mut self) {
        self.terminate_for_drop();
    }
}

struct Owner {
    queue: Queue,
    broker: UnixStream,
    broker_frame: BrokerFrameReader,
    core: BrokerOwner,
    worker: OwnedProcess,
    viewer: Option<OwnedProcess>,
    worker_input: Option<ChildStdin>,
    origin: Instant,
    is_shutdown: fn(&[u8]) -> bool,
}

impl Owner {
    fn now_ns(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    fn sync_control_handle(&mut self) {
        if self.core.stdin_closed() {
            self.worker_input.take();
        }
    }

    fn reply(&mut self, bytes: [u8; BROKER_REQUEST_BYTES]) -> io::Result<()> {
        match self.broker.write(&bytes) {
            Ok(BROKER_REQUEST_BYTES) => Ok(()),
            Ok(_) => Err(io::Error::other("cleanup broker reply was partial")),
            Err(error) => Err(error),
        }
    }

    fn probe_worker_exit(&mut self) -> io::Result<Option<std::process::ExitStatus>> {
        if self.core.worker_is_exited() {
            return Ok(None);
        }
        self.worker.try_wait_exit()
    }

    fn probe_viewer_exit(&mut self) -> io::Result<Option<std::process::ExitStatus>> {
        if self.core.viewer_is_exited() {
            return Ok(None);
        }
        match self.viewer.as_mut() {
            Some(viewer) => viewer.try_wait_exit(),
            None => Ok(None),
        }
    }

    fn observe_worker_exit(
        &mut self,
        status: std::process::ExitStatus,
        now_ns: u64,
    ) -> io::Result<()> {
        self.apply_event(
            BrokerOwnerEvent::WorkerExitObserved(process_exit(status)),
            now_ns,
        )
    }

    fn observe_viewer_exit(
        &mut self,
        status: std::process::ExitStatus,
        now_ns: u64,
    ) -> io::Result<()> {
        self.apply_event(
            BrokerOwnerEvent::ViewerExitObserved(process_exit(status)),
            now_ns,
        )
    }

    fn deliver_worker_signal(&mut self, signal: CoreSignal, now_ns: u64) -> io::Result<()> {
        if let Some(status) = self.probe_worker_exit()? {
            return self.observe_worker_exit(status, now_ns);
        }
        match self.worker.send_signal_raw(core_signal_to_os(signal))? {
            SignalDelivery::Sent => Ok(()),
            SignalDelivery::Exited(status) => self.observe_worker_exit(status, now_ns),
        }
    }

    fn deliver_worker_kill(&mut self, now_ns: u64) -> io::Result<()> {
        if let Some(status) = self.probe_worker_exit()? {
            return self.observe_worker_exit(status, now_ns);
        }
        match self.worker.kill_with_label("worker")? {
            SignalDelivery::Sent => Ok(()),
            SignalDelivery::Exited(status) => self.observe_worker_exit(status, now_ns),
        }
    }

    fn deliver_viewer_signal(&mut self, signal: CoreSignal, now_ns: u64) -> io::Result<()> {
        if self.viewer.is_none() {
            return Ok(());
        }
        if let Some(status) = self.probe_viewer_exit()? {
            return self.observe_viewer_exit(status, now_ns);
        }
        let delivery = {
            let Some(viewer) = self.viewer.as_mut() else {
                return Ok(());
            };
            viewer.send_signal_raw(core_signal_to_os(signal))
        };
        match delivery? {
            SignalDelivery::Sent => Ok(()),
            SignalDelivery::Exited(status) => self.observe_viewer_exit(status, now_ns),
        }
    }

    fn deliver_viewer_kill(&mut self, now_ns: u64) -> io::Result<()> {
        if self.viewer.is_none() {
            return Ok(());
        }
        if let Some(status) = self.probe_viewer_exit()? {
            return self.observe_viewer_exit(status, now_ns);
        }
        let delivery = {
            let Some(viewer) = self.viewer.as_mut() else {
                return Ok(());
            };
            viewer.kill_with_label("viewer")
        };
        match delivery? {
            SignalDelivery::Sent => Ok(()),
            SignalDelivery::Exited(status) => self.observe_viewer_exit(status, now_ns),
        }
    }

    fn execute_effect(&mut self, effect: BrokerOwnerEffect, now_ns: u64) -> io::Result<()> {
        match effect {
            BrokerOwnerEffect::Reply(reply) => self.reply(reply.encode()),
            BrokerOwnerEffect::Diagnostic(diag) => {
                diagnostic(&diag.to_string());
                Ok(())
            }
            BrokerOwnerEffect::SpawnViewer => Err(io::Error::other(
                "cleanup broker viewer spawn requires a request context",
            )),
            BrokerOwnerEffect::SignalViewer(signal) => {
                self.deliver_viewer_signal(signal, now_ns)
            }
            BrokerOwnerEffect::KillViewer => self.deliver_viewer_kill(now_ns),
            BrokerOwnerEffect::SignalWorker(signal) => {
                self.deliver_worker_signal(signal, now_ns)
            }
            BrokerOwnerEffect::KillWorker => self.deliver_worker_kill(now_ns),
        }
    }

    fn execute_effects(
        &mut self,
        effects: Vec<BrokerOwnerEffect>,
        now_ns: u64,
    ) -> io::Result<()> {
        let mut deferred_error = None;
        for effect in effects {
            let is_kill = matches!(
                effect,
                BrokerOwnerEffect::KillViewer | BrokerOwnerEffect::KillWorker
            );
            match self.execute_effect(effect, now_ns) {
                Ok(()) => {}
                Err(error) if is_kill => {
                    if deferred_error.is_none() {
                        deferred_error = Some(error);
                    }
                }
                Err(error) => return Err(error),
            }
        }
        match deferred_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn apply_event(&mut self, event: BrokerOwnerEvent<'_>, now_ns: u64) -> io::Result<()> {
        let is_shutdown = self.is_shutdown;
        let effects = self
            .core
            .apply(event, now_ns, is_shutdown)
            .map_err(owner_error)?;
        self.sync_control_handle();
        self.execute_effects(effects, now_ns)
    }

    fn spawn_viewer(&mut self, make_viewer: &impl Fn(u16) -> Command) -> io::Result<()> {
        let reservation = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = reservation.local_addr()?.port();
        let mut command = make_viewer(port);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        prepare_child(&mut command, None);
        drop(reservation);
        let (mut process, observed_exit) = match OwnedProcess::spawn(&mut command, &self.queue) {
            Ok(spawned) => spawned,
            Err(error) => {
                diagnostic(&format!("cannot spawn owned viewer: {error}"));
                let now_ns = self.now_ns();
                return self.apply_event(BrokerOwnerEvent::ViewerSpawnFailed, now_ns);
            }
        };
        let pid = Pid(process.id());
        let now_ns = self.now_ns();
        let effects = match self.core.apply(
            BrokerOwnerEvent::ViewerSpawned { pid, port },
            now_ns,
            self.is_shutdown,
        ) {
            Ok(effects) => effects,
            Err(error) => {
                process.terminate_for_drop();
                return Err(owner_error(error));
            }
        };
        if let Some(status) = observed_exit {
            let quiet = self
                .core
                .apply(
                    BrokerOwnerEvent::ViewerExitObserved(process_exit(status)),
                    now_ns,
                    self.is_shutdown,
                )
                .map_err(owner_error)?;
            if !quiet.is_empty() {
                self.execute_effects(quiet, now_ns)?;
            }
        }
        self.viewer = Some(process);
        self.sync_control_handle();
        self.execute_effects(effects, now_ns)
    }

    fn rpc(&mut self, make_viewer: &impl Fn(u16) -> Command) -> io::Result<()> {
        let read = {
            let broker = &mut self.broker;
            let frame = &mut self.broker_frame;
            broker.read(frame.spare_mut())
        };
        match read {
            Ok(0) => {
                self.queue.register(Event::descriptor(
                    self.broker.as_raw_fd(),
                    EventFilter::Read,
                    EventFlags::DELETE,
                    EventFflags::NONE,
                )?)?;
                let now_ns = self.now_ns();
                self.apply_event(BrokerOwnerEvent::BrokerClosed, now_ns)?;
                return Ok(());
            }
            Ok(count) => self.broker_frame.commit(count),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) => return Err(error),
        }
        let Some(frame) = self.broker_frame.take_frame() else {
            return Ok(());
        };
        if let Ok(request) = BrokerRequest::decode(&frame)
            && self.core.viewer_request_requires_probe(request)
        {
            if let Some(status) = self.probe_viewer_exit()? {
                let now_ns = self.now_ns();
                self.apply_event(
                    BrokerOwnerEvent::ViewerExitObserved(process_exit(status)),
                    now_ns,
                )?;
            }
        }
        let now_ns = self.now_ns();
        let effects = self
            .core
            .apply(BrokerOwnerEvent::BrokerFrame(frame), now_ns, self.is_shutdown)
            .map_err(owner_error)?;
        self.sync_control_handle();
        for effect in effects {
            match effect {
                BrokerOwnerEffect::SpawnViewer => self.spawn_viewer(make_viewer)?,
                other => self.execute_effect(other, now_ns)?,
            }
        }
        Ok(())
    }

    fn reap(&mut self) -> io::Result<()> {
        let worker_exit = self.probe_worker_exit()?;
        let viewer_exit = self.probe_viewer_exit()?;
        let now_ns = self.now_ns();
        self.apply_event(
            BrokerOwnerEvent::Reap {
                worker_exit: worker_exit.map(process_exit),
                viewer_exit: viewer_exit.map(process_exit),
            },
            now_ns,
        )
    }

    fn forward_input(&mut self) -> io::Result<()> {
        let Some(plan) = self
            .core
            .control_read_plan()
            .map_err(owner_error)?
        else {
            return Ok(());
        };
        let mut buffer = [0_u8; CONTROL_READ_CHUNK_BYTES];
        let amount = plan.max_bytes.min(buffer.len());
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
            let now_ns = self.now_ns();
            return self.apply_event(BrokerOwnerEvent::ControlClosed, now_ns);
        }
        let now_ns = self.now_ns();
        self.apply_event(
            BrokerOwnerEvent::ControlBytes {
                bytes: &buffer[..count],
                plan,
            },
            now_ns,
        )
    }

    fn write_control(&mut self) -> io::Result<()> {
        let write_result = {
            let remaining = match self.core.pending_control_remaining() {
                Some(bytes) if !bytes.is_empty() => bytes,
                Some(_) => {
                    let now_ns = self.now_ns();
                    return self.apply_event(BrokerOwnerEvent::ControlWritten { count: 0 }, now_ns);
                }
                None => return Ok(()),
            };
            let Some(input) = self.worker_input.as_mut() else {
                return Err(io::Error::other("capture control is closed"));
            };
            input.write(remaining)
        };
        match write_result {
            Ok(0) => Err(io::Error::other("capture control wrote no bytes")),
            Ok(count) => {
                let now_ns = self.now_ns();
                self.apply_event(BrokerOwnerEvent::ControlWritten { count }, now_ns)
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn deadlines(&mut self) -> io::Result<Option<Duration>> {
        let now_ns = self.now_ns();
        self.apply_event(BrokerOwnerEvent::Deadlines, now_ns)?;
        let next = self.core.next_deadline_ns();
        let now_ns = self.now_ns();
        Ok(next.map(|deadline| Duration::from_nanos(deadline.saturating_sub(now_ns))))
    }

    fn abandon_on_error(&mut self) {
        let now_ns = self.now_ns();
        let is_shutdown = self.is_shutdown;
        if let Ok(effects) = self.core.apply(BrokerOwnerEvent::OwnerError, now_ns, is_shutdown) {
            self.sync_control_handle();
            let _ = self.execute_effects(effects, now_ns);
        }
    }

    fn run(&mut self, make_viewer: &impl Fn(u16) -> Command) -> io::Result<ExitCode> {
        loop {
            self.reap()?;
            if let Some(completion) = self.core.completion() {
                diagnostic(&completion.diagnostic.to_string());
                return Ok(ExitCode::from(completion.exit.exit_code()));
            }
            let timeout = self.deadlines()?;
            let stdin_disabled = self.core.stdin_closed() || self.core.has_pending_control();
            let stdin_event = Event::descriptor(
                libc::STDIN_FILENO,
                EventFilter::Read,
                EventFlags::ADD
                    | if stdin_disabled {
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
                        | if self.core.has_pending_control() {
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
                        let now_ns = self.now_ns();
                        let signal = if event.matched_signal() == Some(Signal::User1) {
                            CoreSignal::User1
                        } else {
                            CoreSignal::Interrupt
                        };
                        self.apply_event(BrokerOwnerEvent::Signal(signal), now_ns)?;
                    }
                    EventFilter::Read => {
                        if event.ident() == broker_ident {
                            self.rpc(make_viewer)?;
                        } else if event.ident() == stdin_ident {
                            self.forward_input()?;
                        }
                    }
                    EventFilter::Write => self.write_control()?,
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
        let (mut worker, observed_worker_exit) = OwnedProcess::spawn(&mut worker, &queue)?;
        drop(endpoint);
        let worker_input = worker
            .child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("missing worker control"))?;
        set_nonblocking(worker_input.as_raw_fd(), NonBlocking::Enabled)?;
        let mut core = BrokerOwner::new(PRODUCTION_BROKER_POLICY);
        if let Some(status) = observed_worker_exit {
            let _ = core.apply(
                BrokerOwnerEvent::WorkerExitObserved(process_exit(status)),
                0,
                is_shutdown,
            );
        }
        let mut owner = Owner {
            queue,
            broker,
            broker_frame: BrokerFrameReader::new(),
            core,
            worker,
            viewer: None,
            worker_input: Some(worker_input),
            origin: Instant::now(),
            is_shutdown,
        };
        match owner.run(&make_viewer) {
            Ok(code) => Ok(code),
            Err(error) => {
                diagnostic(&format!(
                    "owner failed: {error}; recording completion is unconfirmed"
                ));
                owner.abandon_on_error();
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
    ViewerLeaseError::Rejected.to_string()
}

fn exchange(
    frame: [u8; BROKER_REQUEST_BYTES],
) -> Result<[u8; BROKER_REQUEST_BYTES], String> {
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
    core: ViewerLeaseCore,
    pub port: u16,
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
        let reply = StartViewerReply::decode(&bytes).map_err(|error| error.to_string())?;
        let core = ViewerLeaseCore::from_reply(reply).map_err(|error| error.to_string())?;
        let port = core.port();
        Ok(Self { core, port })
    }

    pub fn presence(&self) -> ViewerPresence {
        let request = match self.core.presence_request() {
            Ok(request) => request,
            Err(error) => return ViewerPresence::Unknown(error.to_string()),
        };
        let bytes = match exchange(request.encode()) {
            Ok(bytes) => bytes,
            Err(error) => return ViewerPresence::Unknown(error),
        };
        let reply = ViewerStatusReply::decode(&bytes);
        match self.core.apply_presence_reply(reply) {
            Ok(LeasePresence::Running) => ViewerPresence::Running,
            Ok(LeasePresence::Exited) => ViewerPresence::Exited,
            Err(error) => ViewerPresence::Unknown(error.to_string()),
        }
    }

    pub fn stop(&mut self) -> Result<(), String> {
        let Some(request) = self.core.stop_request() else {
            return Ok(());
        };
        let bytes = exchange(request.encode())?;
        let reply = StopViewerReply::decode(&bytes);
        self.core
            .apply_stop_reply(reply)
            .map_err(|error| error.to_string())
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
