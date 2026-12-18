use super::command_queue::BridgeCommandQueue;
use super::state::{BridgeState, HarvestedSnapshot, PublishInput, PublishedSnapshot};
use super::{
    BridgeCommandOutcome, BridgeMessage, BridgeSnapshot, CachedDiscovery, MAX_BRIDGE_MESSAGE_BYTES,
    PaintEvidence, bridge_bench,
};
use crate::process_supervisor::Supervisor;
use app_service_core::{CommandSource, ServiceCommand};
use std::{
    fmt,
    io::{self, Read, Write},
    os::unix::{
        fs::{FileTypeExt, MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    task::{Context, Poll, Waker},
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const PUBLISH_INTERVAL: Duration = Duration::from_millis(100);
const ACCEPT_RETRY_INITIAL_DELAY: Duration = Duration::from_millis(10);
const ACCEPT_RETRY_MAXIMUM_DELAY: Duration = Duration::from_millis(500);
pub(super) const BRIDGE_COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BridgeWakeOutcome {
    Changed(u64),
    TimedOut,
    Closed,
}

#[derive(Default)]
struct BridgeWakeState {
    generation: u64,
    closed: bool,
}

struct BridgeWake {
    state: Mutex<BridgeWakeState>,
    changed: Condvar,
}

impl BridgeWake {
    fn new() -> Self {
        Self {
            state: Mutex::new(BridgeWakeState::default()),
            changed: Condvar::new(),
        }
    }

    fn generation(&self) -> u64 {
        lock_unpoisoned(&self.state).generation
    }

    fn notify(&self) {
        let mut state = lock_unpoisoned(&self.state);
        if state.closed {
            return;
        }
        state.generation = state.generation.wrapping_add(1);
        drop(state);
        self.changed.notify_all();
    }

    fn close(&self) {
        let mut state = lock_unpoisoned(&self.state);
        state.closed = true;
        state.generation = state.generation.wrapping_add(1);
        drop(state);
        self.changed.notify_all();
    }

    fn wait_since(&self, observed: u64, deadline: Option<Instant>) -> BridgeWakeOutcome {
        let mut state = lock_unpoisoned(&self.state);
        loop {
            if state.closed {
                return BridgeWakeOutcome::Closed;
            }
            if state.generation != observed {
                return BridgeWakeOutcome::Changed(state.generation);
            }
            let Some(deadline) = deadline else {
                state = match self.changed.wait(state) {
                    Ok(state) => state,
                    Err(poisoned) => {
                        eprintln!("agent bridge wake lock was poisoned: {poisoned}");
                        poisoned.into_inner()
                    }
                };
                continue;
            };
            let now = Instant::now();
            if now >= deadline {
                return BridgeWakeOutcome::TimedOut;
            }
            let (next, result) = match self
                .changed
                .wait_timeout(state, deadline.saturating_duration_since(now))
            {
                Ok(outcome) => outcome,
                Err(poisoned) => {
                    eprintln!("agent bridge wake lock was poisoned: {poisoned}");
                    poisoned.into_inner()
                }
            };
            state = next;
            if result.timed_out() {
                if state.closed {
                    return BridgeWakeOutcome::Closed;
                }
                if state.generation != observed {
                    return BridgeWakeOutcome::Changed(state.generation);
                }
                return BridgeWakeOutcome::TimedOut;
            }
        }
    }

    fn wait_closed(&self, timeout: Duration) -> bool {
        let mut state = lock_unpoisoned(&self.state);
        let deadline = Instant::now() + timeout;
        loop {
            if state.closed {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (next, _) = match self
                .changed
                .wait_timeout(state, deadline.saturating_duration_since(now))
            {
                Ok(outcome) => outcome,
                Err(poisoned) => {
                    eprintln!("agent bridge shutdown lock was poisoned: {poisoned}");
                    poisoned.into_inner()
                }
            };
            state = next;
        }
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            eprintln!("agent bridge state lock was poisoned: {poisoned}");
            poisoned.into_inner()
        }
    }
}

struct BridgeWaker(Arc<BridgeWake>);

impl std::task::Wake for BridgeWaker {
    fn wake(self: Arc<Self>) {
        self.0.notify();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.notify();
    }
}

#[derive(Clone, Debug)]
pub(crate) enum BridgeWorkerFault {
    ConnectionSpawn { source: Arc<io::Error> },
    ListenerAccept { source: Arc<io::Error> },
}

impl PartialEq for BridgeWorkerFault {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::ConnectionSpawn { source: left },
                Self::ConnectionSpawn { source: right },
            )
            | (
                Self::ListenerAccept { source: left },
                Self::ListenerAccept { source: right },
            ) => {
                left.kind() == right.kind()
                    && left.raw_os_error() == right.raw_os_error()
                    && left.as_ref().to_string() == right.as_ref().to_string()
            }
            _ => false,
        }
    }
}

impl Eq for BridgeWorkerFault {}

impl BridgeWorkerFault {
    fn clone_io_error(error: &io::Error) -> io::Error {
        match error.raw_os_error() {
            Some(code) if error.kind() != io::ErrorKind::Other => io::Error::from_raw_os_error(code),
            _ => io::Error::new(error.kind(), error.to_string()),
        }
    }

    fn connection_spawn(error: &io::Error) -> Self {
        Self::ConnectionSpawn {
            source: Arc::new(Self::clone_io_error(error)),
        }
    }

    fn listener_accept(error: &io::Error) -> Self {
        Self::ListenerAccept {
            source: Arc::new(Self::clone_io_error(error)),
        }
    }
}

impl fmt::Display for BridgeWorkerFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ConnectionSpawn { source } => write!(
                f,
                "connection worker failed to start ({:?}): {}",
                source.kind(),
                source.as_ref()
            ),
            Self::ListenerAccept { source } => {
                write!(
                    f,
                    "listener accept failed ({:?}): {}",
                    source.kind(),
                    source.as_ref()
                )
            }
        }
    }
}

impl std::error::Error for BridgeWorkerFault {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::ConnectionSpawn { source } | Self::ListenerAccept { source } => {
                Some(source.as_ref() as &(dyn std::error::Error + 'static))
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AcceptFailurePolicy {
    Retry,
    FailClosed,
}

fn accept_failure_policy(error: &io::Error) -> AcceptFailurePolicy {
    match error.kind() {
        io::ErrorKind::Interrupted
        | io::ErrorKind::WouldBlock
        | io::ErrorKind::ConnectionAborted
        | io::ErrorKind::ConnectionReset
        | io::ErrorKind::TimedOut => AcceptFailurePolicy::Retry,
        _ => match error.raw_os_error() {
            Some(
                libc::EMFILE
                | libc::ENFILE
                | libc::ENOBUFS
                | libc::ENOMEM
                | libc::EAGAIN
                | libc::EINTR
                | libc::ECONNABORTED
                | libc::EPROTO,
            ) => AcceptFailurePolicy::Retry,
            _ => AcceptFailurePolicy::FailClosed,
        },
    }
}

fn latch_worker_fault(faults: &Mutex<Option<BridgeWorkerFault>>, fault: BridgeWorkerFault) -> bool {
    let changed = {
        let mut current = lock_unpoisoned(faults);
        if current.as_ref() == Some(&fault) {
            false
        } else {
            *current = Some(fault.clone());
            true
        }
    };
    if changed {
        eprintln!("agent bridge worker failure: {fault}");
    }
    changed
}

#[derive(Clone, Copy)]
struct SocketFileIdentity {
    device: u64,
    inode: u64,
}

#[derive(Clone, Copy)]
enum SocketIdentity {
    Unverified,
    Verified(SocketFileIdentity),
}

impl SocketIdentity {
    fn from_path(path: &Path) -> Self {
        std::fs::metadata(path).map_or(Self::Unverified, |metadata| {
            Self::Verified(SocketFileIdentity {
                device: metadata.dev(),
                inode: metadata.ino(),
            })
        })
    }

    fn matches(self, metadata: &std::fs::Metadata) -> bool {
        match self {
            Self::Unverified => true,
            Self::Verified(identity) => {
                metadata.dev() == identity.device && metadata.ino() == identity.inode
            }
        }
    }
}

enum BridgeWorkers {
    Running {
        harvest: JoinHandle<()>,
        listener: JoinHandle<()>,
    },
    Stopped,
}

pub(crate) struct AgentBridge {
    state: Arc<Mutex<BridgeState>>,
    socket_path: PathBuf,
    socket_identity: SocketIdentity,
    stop: Arc<AtomicBool>,
    wake: Arc<BridgeWake>,
    shutdown: Arc<BridgeWake>,
    faults: Arc<Mutex<Option<BridgeWorkerFault>>>,
    workers: BridgeWorkers,
}

impl AgentBridge {
    pub(crate) fn start(
        supervisor: Supervisor,
        socket_path: PathBuf,
        commands: BridgeCommandQueue,
    ) -> io::Result<Self> {
        prepare_socket_path(&socket_path)?;
        let listener = UnixListener::bind(&socket_path)?;
        std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))?;
        let socket_identity = SocketIdentity::from_path(&socket_path);
        let state = Arc::new(Mutex::new(BridgeState::with_first_sequence_one()));
        let stop = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(BridgeWake::new());
        let shutdown = Arc::new(BridgeWake::new());
        let faults = Arc::new(Mutex::new(None));
        let harvest_state = Arc::clone(&state);
        let harvest_stop = Arc::clone(&stop);
        let harvest_wake = Arc::clone(&wake);
        let harvest_supervisor = supervisor.clone();
        let harvest_thread = thread::Builder::new()
            .name("agent-bridge-harvest".to_owned())
            .spawn(move || {
                harvest_loop(
                    harvest_supervisor,
                    harvest_state,
                    harvest_stop,
                    harvest_wake,
                )
            });
        let harvest_thread = match harvest_thread {
            Ok(handle) => handle,
            Err(error) => {
                remove_created_socket(&socket_path, socket_identity);
                return Err(error);
            }
        };
        let listener_state = Arc::clone(&state);
        let listener_stop = Arc::clone(&stop);
        let listener_wake = Arc::clone(&wake);
        let listener_shutdown = Arc::clone(&shutdown);
        let listener_faults = Arc::clone(&faults);
        let listener_thread = thread::Builder::new()
            .name("agent-bridge-listener".to_owned())
            .spawn(move || {
                listener_loop(
                    listener,
                    listener_state,
                    commands,
                    listener_stop,
                    listener_wake,
                    listener_shutdown,
                    listener_faults,
                )
            });
        let listener_thread = match listener_thread {
            Ok(handle) => handle,
            Err(error) => {
                stop.store(true, Ordering::SeqCst);
                wake.close();
                if harvest_thread.join().is_err() {
                    eprintln!("agent bridge harvest thread panicked while aborting startup");
                }
                remove_created_socket(&socket_path, socket_identity);
                return Err(error);
            }
        };
        Ok(Self {
            state,
            socket_path,
            socket_identity,
            stop,
            wake,
            shutdown,
            faults,
            workers: BridgeWorkers::Running {
                harvest: harvest_thread,
                listener: listener_thread,
            },
        })
    }

    pub(crate) fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub(crate) fn worker_fault(&self) -> Option<BridgeWorkerFault> {
        lock_unpoisoned(&self.faults).clone()
    }

    pub(crate) fn set_harvest(
        &self,
        discovery: Option<CachedDiscovery>,
        paint: Option<PaintEvidence>,
    ) {
        let changed = {
            let mut state = lock_state(&self.state);
            state.set_harvest(discovery, paint)
        };
        if changed {
            self.wake.notify();
        }
    }

    fn request_shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.wake.close();
        self.shutdown.close();
        if let Err(error) = UnixStream::connect(&self.socket_path)
            && !matches!(
                error.kind(),
                io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
            )
        {
            eprintln!("agent bridge shutdown wake connection failed: {error}");
        }
        if let BridgeWorkers::Running { harvest, listener } =
            std::mem::replace(&mut self.workers, BridgeWorkers::Stopped)
        {
            if listener.join().is_err() {
                eprintln!("agent bridge listener thread panicked during shutdown");
            }
            if harvest.join().is_err() {
                eprintln!("agent bridge harvest thread panicked during shutdown");
            }
        }
        let fault = lock_unpoisoned(&self.faults).clone();
        if let Some(fault) = fault {
            eprintln!("agent bridge stopped with latched worker failure: {fault}");
        }
        remove_created_socket(&self.socket_path, self.socket_identity);
    }
}

impl Drop for AgentBridge {
    fn drop(&mut self) {
        self.request_shutdown();
    }
}

fn env_path_value(name: &str) -> Option<String> {
    match std::env::var(name) {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            eprintln!("agent bridge environment variable {name} is not valid UTF-8");
            None
        }
    }
}

pub(crate) fn socket_path_from_env() -> Option<PathBuf> {
    let socket = env_path_value("PROPHESEE_AGENT_BRIDGE_SOCKET");
    let directory = env_path_value("PROPHESEE_AGENT_BRIDGE_DIR");
    resolve_socket_path(socket.as_deref(), directory.as_deref())
}

pub(super) fn resolve_socket_path(
    socket: Option<&str>,
    directory: Option<&str>,
) -> Option<PathBuf> {
    if let Some(socket) = socket.filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(socket));
    }
    directory
        .filter(|value| !value.is_empty())
        .map(|value| PathBuf::from(value).join("bridge.sock"))
}

fn lock_state(state: &Mutex<BridgeState>) -> MutexGuard<'_, BridgeState> {
    lock_unpoisoned(state)
}

fn now_wall_clock_unix_ms() -> u64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_millis().min(u128::from(u64::MAX)) as u64,
        Err(error) => {
            eprintln!("system wall clock precedes the Unix epoch: {error}");
            0
        }
    }
}

fn publish_snapshot(supervisor: &Supervisor, state: &Arc<Mutex<BridgeState>>) {
    let snapshot = supervisor.snapshot_shared();
    let PublishInput {
        bridge_sequence,
        discovery,
        paint,
    } = {
        let mut guard = lock_state(state);
        guard.begin_publish()
    };
    let harvested_wall_clock_unix_ms = now_wall_clock_unix_ms();
    let diagnostic_sequence = snapshot
        .diagnostics
        .as_ref()
        .map(|diagnostics| diagnostics.diagnostic_sequence);
    let session_generation = snapshot
        .diagnostics
        .as_ref()
        .map(|diagnostics| diagnostics.session_generation)
        .or_else(|| {
            snapshot
                .configuration_state
                .as_ref()
                .map(|configuration| configuration.session_generation)
        });
    let sensor_clock_us = snapshot
        .diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.acquisition.sensor_clock_us);
    let dto = BridgeSnapshot::from_snapshot(
        snapshot.as_ref(),
        discovery,
        paint,
        bridge_bench(supervisor),
    );
    let mut guard = lock_state(state);
    guard.publish(HarvestedSnapshot {
        bridge_sequence,
        harvested_wall_clock_unix_ms,
        diagnostic_sequence,
        session_generation,
        sensor_clock_us,
        snapshot: Arc::new(dto),
    });
}

fn latest_publication(state: &Mutex<BridgeState>) -> Option<PublishedSnapshot> {
    let now = now_wall_clock_unix_ms();
    lock_state(state).latest_publication(now)
}

#[derive(serde::Serialize)]
struct BorrowedSnapshotEnvelope<'a> {
    bridge_sequence: u64,
    harvested_wall_clock_unix_ms: u64,
    snapshot_age_ms: u64,
    stale: bool,
    diagnostic_sequence: Option<u64>,
    session_generation: Option<u64>,
    sensor_clock_us: Option<u64>,
    snapshot: &'a BridgeSnapshot,
}

impl<'a> BorrowedSnapshotEnvelope<'a> {
    fn from_publication(publication: &'a PublishedSnapshot) -> Self {
        Self {
            bridge_sequence: publication.bridge_sequence,
            harvested_wall_clock_unix_ms: publication.harvested_wall_clock_unix_ms,
            snapshot_age_ms: publication.snapshot_age_ms,
            stale: publication.stale,
            diagnostic_sequence: publication.diagnostic_sequence,
            session_generation: publication.session_generation,
            sensor_clock_us: publication.sensor_clock_us,
            snapshot: publication.snapshot.as_ref(),
        }
    }
}

#[derive(serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum OutgoingBridgeMessage<'a> {
    Response {
        id: u64,
        result: Box<Result<BorrowedSnapshotEnvelope<'a>, String>>,
    },
}

struct HarvestSchedule {
    interval: Duration,
    next_publish_at: Instant,
    dirty: bool,
}

impl HarvestSchedule {
    fn new(now: Instant, interval: Duration) -> Self {
        Self {
            interval,
            next_publish_at: now + interval,
            dirty: false,
        }
    }

    fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    fn observe_harvest_dirty(&mut self, dirty: bool) {
        if dirty {
            self.mark_dirty();
        }
    }

    fn deadline(&self) -> Option<Instant> {
        self.dirty.then_some(self.next_publish_at)
    }

    fn due(&self, now: Instant) -> bool {
        self.dirty && now >= self.next_publish_at
    }

    fn published(&mut self, now: Instant) {
        self.dirty = false;
        self.next_publish_at = now + self.interval;
    }
}

fn harvest_loop(
    supervisor: Supervisor,
    state: Arc<Mutex<BridgeState>>,
    stop: Arc<AtomicBool>,
    wake: Arc<BridgeWake>,
) {
    let subscription = supervisor.subscribe();
    let waker = Waker::from(Arc::new(BridgeWaker(Arc::clone(&wake))));
    let mut context = Context::from_waker(&waker);
    let mut changed = Box::pin(subscription.changed());
    let mut subscription_closed = false;
    loop {
        match changed.as_mut().poll(&mut context) {
            Poll::Ready(true) => changed = Box::pin(subscription.changed()),
            Poll::Ready(false) => {
                subscription_closed = true;
                break;
            }
            Poll::Pending => break,
        }
    }
    publish_snapshot(&supervisor, &state);
    let mut schedule = HarvestSchedule::new(Instant::now(), PUBLISH_INTERVAL);
    while !stop.load(Ordering::SeqCst) && !subscription_closed {
        let observed = wake.generation();
        if stop.load(Ordering::SeqCst) {
            break;
        }
        schedule.observe_harvest_dirty(lock_state(&state).harvest_dirty());
        loop {
            match changed.as_mut().poll(&mut context) {
                Poll::Ready(true) => {
                    schedule.mark_dirty();
                    changed = Box::pin(subscription.changed());
                }
                Poll::Ready(false) => {
                    subscription_closed = true;
                    break;
                }
                Poll::Pending => break,
            }
        }
        if subscription_closed {
            break;
        }
        if schedule.due(Instant::now()) {
            publish_snapshot(&supervisor, &state);
            schedule.published(Instant::now());
            continue;
        }
        match wake.wait_since(observed, schedule.deadline()) {
            BridgeWakeOutcome::Closed => break,
            BridgeWakeOutcome::TimedOut | BridgeWakeOutcome::Changed(_) => {}
        }
    }
}

trait ConnectionAccept {
    fn accept_connection(&self) -> io::Result<UnixStream>;
}

impl ConnectionAccept for UnixListener {
    fn accept_connection(&self) -> io::Result<UnixStream> {
        self.accept().map(|(stream, _)| stream)
    }
}

trait ConnectionSpawner {
    fn spawn_connection(
        &mut self,
        stream: UnixStream,
        state: Arc<Mutex<BridgeState>>,
        commands: BridgeCommandQueue,
        stop: Arc<AtomicBool>,
    ) -> io::Result<()>;
}

struct ThreadConnectionSpawner;

impl ConnectionSpawner for ThreadConnectionSpawner {
    fn spawn_connection(
        &mut self,
        stream: UnixStream,
        state: Arc<Mutex<BridgeState>>,
        commands: BridgeCommandQueue,
        stop: Arc<AtomicBool>,
    ) -> io::Result<()> {
        thread::Builder::new()
            .name("agent-bridge-connection".to_owned())
            .spawn(move || handle_connection(stream, state, commands, stop))
            .map(|_handle| ())
    }
}

struct AcceptBackoff {
    initial_delay: Duration,
    next_delay: Duration,
    maximum_delay: Duration,
}

impl AcceptBackoff {
    fn new(initial_delay: Duration, maximum_delay: Duration) -> Self {
        let initial_delay = initial_delay.min(maximum_delay);
        Self {
            initial_delay,
            next_delay: initial_delay,
            maximum_delay,
        }
    }

    fn reset(&mut self) {
        self.next_delay = self.initial_delay;
    }

    fn next_delay(&mut self) -> Duration {
        let delay = self.next_delay;
        self.next_delay = self.next_delay.saturating_mul(2).min(self.maximum_delay);
        delay
    }
}

fn listener_loop(
    listener: UnixListener,
    state: Arc<Mutex<BridgeState>>,
    commands: BridgeCommandQueue,
    stop: Arc<AtomicBool>,
    wake: Arc<BridgeWake>,
    shutdown: Arc<BridgeWake>,
    faults: Arc<Mutex<Option<BridgeWorkerFault>>>,
) {
    let mut spawner = ThreadConnectionSpawner;
    run_listener_loop(ListenerLoopContext {
        listener: &listener,
        state,
        commands,
        stop,
        wake,
        shutdown,
        faults,
        spawner: &mut spawner,
    });
}

struct ListenerLoopContext<'a, L: ConnectionAccept, S: ConnectionSpawner> {
    listener: &'a L,
    state: Arc<Mutex<BridgeState>>,
    commands: BridgeCommandQueue,
    stop: Arc<AtomicBool>,
    wake: Arc<BridgeWake>,
    shutdown: Arc<BridgeWake>,
    faults: Arc<Mutex<Option<BridgeWorkerFault>>>,
    spawner: &'a mut S,
}

fn run_listener_loop<L: ConnectionAccept, S: ConnectionSpawner>(
    context: ListenerLoopContext<'_, L, S>,
) {
    let ListenerLoopContext {
        listener,
        state,
        commands,
        stop,
        wake,
        shutdown,
        faults,
        spawner,
    } = context;
    let mut backoff = AcceptBackoff::new(ACCEPT_RETRY_INITIAL_DELAY, ACCEPT_RETRY_MAXIMUM_DELAY);
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        match listener.accept_connection() {
            Ok(stream) => {
                backoff.reset();
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                if let Err(error) = spawner.spawn_connection(
                    stream,
                    Arc::clone(&state),
                    commands.clone(),
                    Arc::clone(&stop),
                ) {
                    if latch_worker_fault(&faults, BridgeWorkerFault::connection_spawn(&error)) {
                        commands.notify();
                    }
                    stop.store(true, Ordering::SeqCst);
                    wake.close();
                    commands.close();
                    break;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                if latch_worker_fault(&faults, BridgeWorkerFault::listener_accept(&error)) {
                    commands.notify();
                }
                if accept_failure_policy(&error) == AcceptFailurePolicy::FailClosed {
                    stop.store(true, Ordering::SeqCst);
                    wake.close();
                    commands.close();
                    break;
                }
                let delay = backoff.next_delay();
                if shutdown.wait_closed(delay) || stop.load(Ordering::SeqCst) {
                    break;
                }
            }
        }
    }
}

pub(super) fn read_frame<R: Read>(reader: &mut R) -> io::Result<Vec<u8>> {
    let mut prefix = [0_u8; 4];
    reader.read_exact(&mut prefix)?;
    let length = u32::from_le_bytes(prefix) as usize;
    if length > MAX_BRIDGE_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bridge message too large",
        ));
    }
    let mut payload = vec![0_u8; length];
    reader.read_exact(&mut payload)?;
    Ok(payload)
}

fn write_frame<W: Write>(writer: &mut W, payload: &[u8]) -> io::Result<()> {
    let length = u32::try_from(payload.len()).map_err(|source| {
        io::Error::new(io::ErrorKind::InvalidInput, source)
    })?;
    writer.write_all(&length.to_le_bytes())?;
    writer.write_all(payload)?;
    writer.flush()
}

fn send_bridge_message<W: Write>(writer: &mut W, message: &BridgeMessage) -> bool {
    send_serialized_message(writer, message)
}

fn send_serialized_message<W: Write>(writer: &mut W, message: &impl serde::Serialize) -> bool {
    let bytes = match serde_json::to_vec(message) {
        Ok(bytes) if bytes.len() <= MAX_BRIDGE_MESSAGE_BYTES => bytes,
        Ok(_) => {
            let fallback = BridgeMessage::Response {
                id: 0,
                result: Box::new(Err("bridge response too large".to_owned())),
            };
            match serde_json::to_vec(&fallback) {
                Ok(bytes) => bytes,
                Err(_) => return false,
            }
        }
        Err(_) => return false,
    };
    write_frame(writer, &bytes).is_ok()
}

fn handle_connection(
    stream: UnixStream,
    state: Arc<Mutex<BridgeState>>,
    commands: BridgeCommandQueue,
    stop: Arc<AtomicBool>,
) {
    let mut writer = match stream.try_clone() {
        Ok(writer) => writer,
        Err(error) => {
            eprintln!("agent bridge connection could not clone its socket: {error}");
            return;
        }
    };
    let mut reader = io::BufReader::new(stream);
    while !stop.load(Ordering::SeqCst) {
        let payload = match read_frame(&mut reader) {
            Ok(payload) => payload,
            Err(error) => {
                if !matches!(
                    error.kind(),
                    io::ErrorKind::UnexpectedEof
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::BrokenPipe
                        | io::ErrorKind::WouldBlock
                ) {
                    eprintln!("agent bridge connection read failed: {error}");
                }
                break;
            }
        };
        let message: BridgeMessage = match serde_json::from_slice(&payload) {
            Ok(message) => message,
            Err(error) => {
                let response = BridgeMessage::Response {
                    id: 0,
                    result: Box::new(Err(format!("malformed bridge message: {error}"))),
                };
                if !send_bridge_message(&mut writer, &response) {
                    break;
                }
                continue;
            }
        };
        let response = match message {
            BridgeMessage::Request { id, .. } => {
                let publication = latest_publication(&state);
                let serialized = publication.as_ref().is_some_and(|publication| {
                    send_serialized_message(
                        &mut writer,
                        &OutgoingBridgeMessage::Response {
                            id,
                            result: Box::new(Ok(BorrowedSnapshotEnvelope::from_publication(
                                publication,
                            ))),
                        },
                    )
                });
                if publication.is_some() {
                    if !serialized {
                        break;
                    }
                    continue;
                }
                BridgeMessage::Response {
                    id,
                    result: Box::new(Err("no snapshot harvested yet".to_owned())),
                }
            }
            BridgeMessage::Command { id, command } => {
                let receiver =
                    commands.enqueue_with_source(ServiceCommand::from(command), CommandSource::Mcp);
                let outcome = match receiver.recv_timeout(BRIDGE_COMMAND_TIMEOUT) {
                    Ok(outcome) => outcome,
                    Err(mpsc::RecvTimeoutError::Timeout) => BridgeCommandOutcome {
                        command,
                        accepted: false,
                        message: "timed out".to_owned(),
                    },
                    Err(mpsc::RecvTimeoutError::Disconnected) => BridgeCommandOutcome {
                        command,
                        accepted: false,
                        message: "command executor unavailable".to_owned(),
                    },
                };
                BridgeMessage::CommandResult { id, outcome }
            }
            BridgeMessage::Response { id, .. } | BridgeMessage::CommandResult { id, .. } => {
                BridgeMessage::Response {
                    id,
                    result: Box::new(Err("unexpected message direction".to_owned())),
                }
            }
        };
        if !send_bridge_message(&mut writer, &response) {
            break;
        }
    }
}

fn ensure_socket_parent_dir(path: &Path) -> io::Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    if parent.as_os_str().is_empty() {
        return Ok(());
    }
    let existed = parent.exists();
    std::fs::create_dir_all(parent)?;
    if !existed {
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn prepare_socket_path(path: &Path) -> io::Result<()> {
    ensure_socket_parent_dir(path)?;
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.file_type().is_socket() => match UnixStream::connect(path) {
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "agent bridge socket already in use",
            )),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                ) =>
            {
                std::fs::remove_file(path)?;
                Ok(())
            }
            Err(error) => Err(error),
        },
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "agent bridge socket path exists and is not a socket",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn remove_created_socket(path: &Path, identity: SocketIdentity) {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => {
            eprintln!("agent bridge socket metadata could not be read: {error}");
            return;
        }
    };
    if !metadata.file_type().is_socket() {
        return;
    }
    if !identity.matches(&metadata) {
        return;
    }
    if let Err(error) = std::fs::remove_file(path)
        && error.kind() != io::ErrorKind::NotFound
    {
        eprintln!("agent bridge socket could not be removed: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Cursor,
        path::PathBuf,
        sync::{Barrier, atomic::AtomicUsize},
    };

    struct FailingListener {
        calls: AtomicUsize,
    }

    impl ConnectionAccept for FailingListener {
        fn accept_connection(&self) -> io::Result<UnixStream> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(io::Error::other("listener failure"))
        }
    }

    struct RetryableListener {
        calls: AtomicUsize,
    }

    impl ConnectionAccept for RetryableListener {
        fn accept_connection(&self) -> io::Result<UnixStream> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "listener would block",
            ))
        }
    }

    struct OnceListener {
        calls: AtomicUsize,
    }

    impl ConnectionAccept for OnceListener {
        fn accept_connection(&self) -> io::Result<UnixStream> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(UnixStream::pair().expect("socket pair").0)
        }
    }

    struct UnusedSpawner;

    impl ConnectionSpawner for UnusedSpawner {
        fn spawn_connection(
            &mut self,
            _stream: UnixStream,
            _state: Arc<Mutex<BridgeState>>,
            _commands: BridgeCommandQueue,
            _stop: Arc<AtomicBool>,
        ) -> io::Result<()> {
            panic!("connection spawn must not be called");
        }
    }

    struct FailingSpawner {
        stop: Arc<AtomicBool>,
        calls: AtomicUsize,
    }

    impl ConnectionSpawner for FailingSpawner {
        fn spawn_connection(
            &mut self,
            stream: UnixStream,
            _state: Arc<Mutex<BridgeState>>,
            _commands: BridgeCommandQueue,
            _stop: Arc<AtomicBool>,
        ) -> io::Result<()> {
            drop(stream);
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.stop.store(true, Ordering::SeqCst);
            Err(io::Error::other("thread spawn failed"))
        }
    }

    #[test]
    fn read_frame_rejects_payloads_over_the_bridge_bound() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&(MAX_BRIDGE_MESSAGE_BYTES as u32 + 1).to_le_bytes());
        let mut cursor = Cursor::new(bytes);
        let error = read_frame(&mut cursor).expect_err("oversized frame rejected");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn socket_path_resolution_prefers_socket_then_directory() {
        assert_eq!(
            resolve_socket_path(Some("selected.sock"), Some("bridge-dir")),
            Some(PathBuf::from("selected.sock"))
        );
        assert_eq!(
            resolve_socket_path(None, Some("bridge-dir")),
            Some(PathBuf::from("bridge-dir").join("bridge.sock"))
        );
        assert_eq!(
            resolve_socket_path(Some(""), Some("bridge-dir")),
            Some(PathBuf::from("bridge-dir").join("bridge.sock"))
        );
        assert_eq!(resolve_socket_path(None, None), None);
    }

    #[test]
    fn bridge_wake_waits_are_latch_and_timeout_driven() {
        let wake = BridgeWake::new();
        let observed = wake.generation();
        assert_eq!(
            wake.wait_since(observed, Some(Instant::now())),
            BridgeWakeOutcome::TimedOut
        );
        wake.notify();
        assert_eq!(
            wake.wait_since(observed, None),
            BridgeWakeOutcome::Changed(observed + 1)
        );
        let current = wake.generation();
        wake.close();
        assert_eq!(wake.wait_since(current, None), BridgeWakeOutcome::Closed);
        assert!(wake.wait_closed(Duration::ZERO));
    }

    #[test]
    fn bridge_wake_thread_wait_returns_on_notify_and_close() {
        let wake = Arc::new(BridgeWake::new());
        let observed = wake.generation();
        let barrier = Arc::new(Barrier::new(2));
        let waiter_wake = Arc::clone(&wake);
        let waiter_barrier = Arc::clone(&barrier);
        let waiter = thread::spawn(move || {
            waiter_barrier.wait();
            waiter_wake.wait_since(observed, None)
        });
        barrier.wait();
        wake.notify();
        assert_eq!(
            waiter.join().expect("notify waiter thread"),
            BridgeWakeOutcome::Changed(observed + 1)
        );
        let current = wake.generation();
        let barrier = Arc::new(Barrier::new(2));
        let waiter_wake = Arc::clone(&wake);
        let waiter_barrier = Arc::clone(&barrier);
        let waiter = thread::spawn(move || {
            waiter_barrier.wait();
            waiter_wake.wait_since(current, None)
        });
        barrier.wait();
        wake.close();
        assert_eq!(
            waiter.join().expect("close waiter thread"),
            BridgeWakeOutcome::Closed
        );
    }

    #[test]
    fn harvest_schedule_coalesces_bursts_and_enforces_bounded_interval() {
        let start = Instant::now();
        let interval = Duration::from_millis(100);
        let mut schedule = HarvestSchedule::new(start, interval);
        assert_eq!(schedule.deadline(), None);
        schedule.mark_dirty();
        assert_eq!(schedule.deadline(), Some(start + interval));
        assert!(!schedule.due(start + Duration::from_millis(99)));
        schedule.mark_dirty();
        assert!(!schedule.due(start + Duration::from_millis(99)));
        assert!(schedule.due(start + interval));
        schedule.published(start + interval);
        assert_eq!(schedule.deadline(), None);
        assert!(!schedule.due(start + interval));
        schedule.observe_harvest_dirty(true);
        assert!(!schedule.due(start + Duration::from_millis(150)));
        assert_eq!(
            schedule.deadline(),
            Some(start + Duration::from_millis(200))
        );
        assert!(schedule.due(start + Duration::from_millis(200)));
    }

    #[test]
    fn accept_backoff_grows_to_cap_and_resets() {
        let mut backoff = AcceptBackoff::new(Duration::from_millis(10), Duration::from_millis(50));
        assert_eq!(backoff.next_delay(), Duration::from_millis(10));
        assert_eq!(backoff.next_delay(), Duration::from_millis(20));
        assert_eq!(backoff.next_delay(), Duration::from_millis(40));
        assert_eq!(backoff.next_delay(), Duration::from_millis(50));
        assert_eq!(backoff.next_delay(), Duration::from_millis(50));
        backoff.reset();
        assert_eq!(backoff.next_delay(), Duration::from_millis(10));
    }

    #[test]
    fn listener_accept_failure_uses_shutdown_wake_without_polling() {
        let listener = RetryableListener {
            calls: AtomicUsize::new(0),
        };
        let wake = Arc::new(BridgeWake::new());
        let shutdown = Arc::new(BridgeWake::new());
        shutdown.close();
        let stop = Arc::new(AtomicBool::new(false));
        let commands = BridgeCommandQueue::new();
        let faults = Arc::new(Mutex::new(None));
        run_listener_loop(ListenerLoopContext {
            listener: &listener,
            state: Arc::new(Mutex::new(BridgeState::with_first_sequence_one())),
            commands: commands.clone(),
            stop: Arc::clone(&stop),
            wake,
            shutdown,
            faults: Arc::clone(&faults),
            spawner: &mut UnusedSpawner,
        });
        assert_eq!(listener.calls.load(Ordering::SeqCst), 1);
        assert!(!stop.load(Ordering::SeqCst));
        assert!(!commands.is_closed());
        assert_eq!(commands.generation(), 1);
        let fault = faults
            .lock()
            .expect("agent bridge service test operation")
            .clone()
            .expect("listener failure is latched");
        assert!(matches!(
            fault,
            BridgeWorkerFault::ListenerAccept { ref source }
                if source.as_ref().to_string() == "listener would block"
        ));
    }

    #[test]
    fn permanent_accept_failure_fails_closed_without_retrying() {
        let listener = FailingListener {
            calls: AtomicUsize::new(0),
        };
        let wake = Arc::new(BridgeWake::new());
        let shutdown = Arc::new(BridgeWake::new());
        let stop = Arc::new(AtomicBool::new(false));
        let commands = BridgeCommandQueue::new();
        let faults = Arc::new(Mutex::new(None));
        run_listener_loop(ListenerLoopContext {
            listener: &listener,
            state: Arc::new(Mutex::new(BridgeState::with_first_sequence_one())),
            commands: commands.clone(),
            stop: Arc::clone(&stop),
            wake,
            shutdown,
            faults: Arc::clone(&faults),
            spawner: &mut UnusedSpawner,
        });
        assert_eq!(listener.calls.load(Ordering::SeqCst), 1);
        assert!(stop.load(Ordering::SeqCst));
        assert!(commands.is_closed());
        assert!(commands.generation() > 0);
        assert!(matches!(
            faults.lock().expect("agent bridge service test operation").clone(),
            Some(BridgeWorkerFault::ListenerAccept { .. })
        ));
    }

    #[test]
    fn listener_connection_spawn_failure_is_latched() {
        let stop = Arc::new(AtomicBool::new(false));
        let listener = OnceListener {
            calls: AtomicUsize::new(0),
        };
        let mut spawner = FailingSpawner {
            stop: Arc::clone(&stop),
            calls: AtomicUsize::new(0),
        };
        let commands = BridgeCommandQueue::new();
        let faults = Arc::new(Mutex::new(None));
        run_listener_loop(ListenerLoopContext {
            listener: &listener,
            state: Arc::new(Mutex::new(BridgeState::with_first_sequence_one())),
            commands: commands.clone(),
            stop: Arc::clone(&stop),
            wake: Arc::new(BridgeWake::new()),
            shutdown: Arc::new(BridgeWake::new()),
            faults: Arc::clone(&faults),
            spawner: &mut spawner,
        });
        assert_eq!(listener.calls.load(Ordering::SeqCst), 1);
        assert_eq!(spawner.calls.load(Ordering::SeqCst), 1);
        assert!(stop.load(Ordering::SeqCst));
        assert!(commands.is_closed());
        let fault = faults
            .lock()
            .expect("agent bridge service test operation")
            .clone()
            .expect("connection spawn failure is latched");
        assert!(matches!(
            fault,
            BridgeWorkerFault::ConnectionSpawn { ref source }
                if source.kind() == io::ErrorKind::Other
                    && source.as_ref().to_string() == "thread spawn failed"
        ));
    }
}
