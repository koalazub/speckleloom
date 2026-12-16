use super::command_queue::BridgeCommandQueue;
use super::state::{BridgeState, HarvestedSnapshot, PublishInput};
use super::{
    BridgeCommandOutcome, BridgeMessage, BridgeSnapshot, BridgeSnapshotEnvelope, CachedDiscovery,
    MAX_BRIDGE_MESSAGE_BYTES, PaintEvidence, bridge_bench,
};
use crate::process_supervisor::Supervisor;
use std::{
    io::{self, Read, Write},
    os::unix::{
        fs::{FileTypeExt, MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    task::{Context, Poll, Waker},
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const PUBLISH_INTERVAL: Duration = Duration::from_millis(100);
pub(super) const BRIDGE_COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

struct BridgeWaker(thread::Thread);

impl std::task::Wake for BridgeWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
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
    harvest_thread: thread::Thread,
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
        let harvest_state = Arc::clone(&state);
        let harvest_stop = Arc::clone(&stop);
        let harvest_supervisor = supervisor.clone();
        let harvest_thread = thread::Builder::new()
            .name("agent-bridge-harvest".to_owned())
            .spawn(move || harvest_loop(harvest_supervisor, harvest_state, harvest_stop));
        let harvest_thread = match harvest_thread {
            Ok(handle) => handle,
            Err(error) => {
                remove_created_socket(&socket_path, socket_identity);
                return Err(error);
            }
        };
        let harvest_wake = harvest_thread.thread().clone();
        let listener_state = Arc::clone(&state);
        let listener_stop = Arc::clone(&stop);
        let listener_thread = thread::Builder::new()
            .name("agent-bridge-listener".to_owned())
            .spawn(move || listener_loop(listener, listener_state, commands, listener_stop));
        let listener_thread = match listener_thread {
            Ok(handle) => handle,
            Err(error) => {
                stop.store(true, Ordering::SeqCst);
                harvest_wake.unpark();
                let _ = harvest_thread.join();
                remove_created_socket(&socket_path, socket_identity);
                return Err(error);
            }
        };
        Ok(Self {
            state,
            socket_path,
            socket_identity,
            stop,
            harvest_thread: harvest_wake,
            workers: BridgeWorkers::Running {
                harvest: harvest_thread,
                listener: listener_thread,
            },
        })
    }

    pub(crate) fn socket_path(&self) -> &Path {
        &self.socket_path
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
            self.harvest_thread.unpark();
        }
    }

    fn request_shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.harvest_thread.unpark();
        let _ = UnixStream::connect(&self.socket_path);
        if let BridgeWorkers::Running { harvest, listener } =
            std::mem::replace(&mut self.workers, BridgeWorkers::Stopped)
        {
            let _ = listener.join();
            let _ = harvest.join();
        }
        remove_created_socket(&self.socket_path, self.socket_identity);
    }
}

impl Drop for AgentBridge {
    fn drop(&mut self) {
        self.request_shutdown();
    }
}

pub(crate) fn socket_path_from_env() -> Option<PathBuf> {
    let socket = std::env::var("PROPHESEE_AGENT_BRIDGE_SOCKET").ok();
    let directory = std::env::var("PROPHESEE_AGENT_BRIDGE_DIR").ok();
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
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn now_wall_clock_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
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
        snapshot: dto,
    });
}

fn latest_envelope(state: &Mutex<BridgeState>) -> Option<BridgeSnapshotEnvelope> {
    let now = now_wall_clock_unix_ms();
    lock_state(state).latest_envelope(now)
}

fn harvest_loop(supervisor: Supervisor, state: Arc<Mutex<BridgeState>>, stop: Arc<AtomicBool>) {
    let subscription = supervisor.subscribe();
    let waker = Waker::from(Arc::new(BridgeWaker(thread::current())));
    publish_snapshot(&supervisor, &state);
    let mut next_publish_at = Instant::now() + PUBLISH_INTERVAL;
    let mut dirty = false;
    'outer: while !stop.load(Ordering::SeqCst) {
        let mut changed = std::pin::pin!(subscription.changed());
        let mut changed_ready = false;
        let mut subscription_closed = false;
        loop {
            if stop.load(Ordering::SeqCst) {
                break 'outer;
            }
            if lock_state(&state).harvest_dirty() {
                dirty = true;
            }
            if !changed_ready {
                let mut context = Context::from_waker(&waker);
                match changed.as_mut().poll(&mut context) {
                    Poll::Ready(true) => {
                        changed_ready = true;
                        dirty = true;
                    }
                    Poll::Ready(false) => {
                        changed_ready = true;
                        subscription_closed = true;
                    }
                    Poll::Pending => {}
                }
            }
            let now = Instant::now();
            if dirty && now >= next_publish_at {
                publish_snapshot(&supervisor, &state);
                dirty = false;
                next_publish_at = Instant::now() + PUBLISH_INTERVAL;
                break;
            }
            if subscription_closed {
                break 'outer;
            }
            if dirty {
                thread::park_timeout(next_publish_at.saturating_duration_since(now));
            } else if changed_ready {
                break;
            } else {
                thread::park();
            }
        }
    }
}

fn listener_loop(
    listener: UnixListener,
    state: Arc<Mutex<BridgeState>>,
    commands: BridgeCommandQueue,
    stop: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _address)) => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                let connection_state = Arc::clone(&state);
                let connection_commands = commands.clone();
                let connection_stop = Arc::clone(&stop);
                let _ = thread::Builder::new()
                    .name("agent-bridge-connection".to_owned())
                    .spawn(move || {
                        handle_connection(
                            stream,
                            connection_state,
                            connection_commands,
                            connection_stop,
                        )
                    });
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                thread::park_timeout(Duration::from_millis(10));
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
    let length = u32::try_from(payload.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "bridge message too large"))?;
    writer.write_all(&length.to_le_bytes())?;
    writer.write_all(payload)?;
    writer.flush()
}

fn send_bridge_message<W: Write>(writer: &mut W, message: &BridgeMessage) -> bool {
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
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = io::BufReader::new(stream);
    while !stop.load(Ordering::SeqCst) {
        let payload = match read_frame(&mut reader) {
            Ok(payload) => payload,
            Err(_) => break,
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
            BridgeMessage::Request { id, .. } => BridgeMessage::Response {
                id,
                result: Box::new(
                    latest_envelope(&state).ok_or_else(|| "no snapshot harvested yet".to_owned()),
                ),
            },
            BridgeMessage::Command { id, command } => {
                let receiver = commands.enqueue(command);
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
            Err(_) => {
                std::fs::remove_file(path)?;
                Ok(())
            }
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
    let Ok(metadata) = std::fs::metadata(path) else {
        return;
    };
    if !metadata.file_type().is_socket() {
        return;
    }
    if !identity.matches(&metadata) {
        return;
    }
    let _ = std::fs::remove_file(path);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Cursor, path::PathBuf};

    #[test]
    fn read_frame_rejects_payloads_over_the_bridge_bound() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&(MAX_BRIDGE_MESSAGE_BYTES as u32 + 1).to_le_bytes());
        let mut cursor = Cursor::new(bytes);
        let error = read_frame(&mut cursor).expect_err("oversized frame rejected");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(error.to_string(), "bridge message too large");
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
}
