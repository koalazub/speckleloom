use crate::{DisplayCadence, SessionWake};
use native_stream_types::{
    MAX_NATIVE_BATCH_EVENTS, NativeBatch, NativeEvent, PiezoBatch, RERUN_PROJECTION_SENSOR_BOUNDS,
    SensorGeometry,
};
use prophesee_events::signals::{SignalAccumulator, SignalConfig};
use prophesee_events::signals_view::{log_signal_frame, log_signal_static};
use rerun::{
    Color, Image, Points2D, Points3D, RecordingStream, RecordingStreamBuilder, Scalars, TextLog,
    ViewCoordinates,
    blueprint::{
        Blueprint, BlueprintPanel, Horizontal, SelectionPanel, Spatial2DView, Spatial3DView, Tabs,
        TextLogView, TimePanel, TimeSeriesView, Vertical,
        components::{PanelState, PlayState},
    },
    external::re_log_encoding::{
        CrateVersion, Decodable, Encoder, EncodingOptions, MessageHeader, MessageKind,
        StreamFooter, StreamHeader,
    },
    log::{ChunkBatcherConfig, LogMsg},
    sink::{GrpcSink, LogSink, SinkFlushError},
};
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    mem::size_of,
    os::unix::{fs::MetadataExt, process::CommandExt},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    process::{Command, ExitCode},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const TIMELINE: &str = "sensor_time_rel_us";
const PIEZO_TIMELINE: &str = "piezo_device_time_us";
const MAX_PIEZO_BATCH_SAMPLES: usize = 65_536;
const MAX_POINTS_PER_POLARITY: usize = 4096;
const MAX_PROJECTION_MEMORY_BYTES: usize = 128 * 1024 * 1024;
const DISPLAY_WINDOW_US: u64 = 10_000;
const XYT_WINDOW_US: u64 = 400_000;
const RERUN_PIPELINE_BYTES: u64 = 16 * 1024 * 1024;
const FLUSH_TIMEOUT: Duration = Duration::from_secs(3);
const RRD_STOP_THRESHOLD_BYTES: u64 = 64 * 1024 * 1024;
const SESSION_STOP_THRESHOLD: Duration = Duration::from_secs(600);
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Connecting,
    Disabled,
    Failed,
}

#[derive(Clone, Debug)]
pub enum StreamSink {
    Viewer,
    #[cfg(test)]
    Memory(Arc<Mutex<Vec<LogMsg>>>),
}

impl PartialEq for StreamSink {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Viewer, Self::Viewer) => true,
            #[cfg(test)]
            (Self::Memory(left), Self::Memory(right)) => Arc::ptr_eq(left, right),
            #[cfg(test)]
            _ => false,
        }
    }
}

type SessionSinks = (
    Option<PathBuf>,
    Option<NativeRrdSink>,
    Option<ViewerOwner>,
    Vec<Box<dyn LogSink>>,
);

#[derive(Clone, Debug)]
pub enum SessionKind {
    Streaming { sink: StreamSink },
    Recording { path: PathBuf },
}

impl PartialEq for SessionKind {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Streaming { sink: left }, Self::Streaming { sink: right }) => left == right,
            (Self::Recording { path: left }, Self::Recording { path: right }) => left == right,
            _ => false,
        }
    }
}

impl SessionKind {
    pub(crate) fn recording_state(&self) -> RecordingState {
        match self {
            Self::Streaming { .. } => RecordingState::NotRecording,
            Self::Recording { .. } => RecordingState::Recording,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingState {
    NotRecording,
    Recording,
    Finalized,
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub generation: u64,
    pub phase: Phase,
    pub session_kind: SessionKind,
    pub recording_state: RecordingState,
    pub sampled_events: u64,
    pub skipped_batches: u64,
    pub queue_bytes: usize,
    pub error: Option<String>,
}

struct SessionStatus {
    snapshot: Mutex<Snapshot>,
    changed: Condvar,
    wake: SessionWake,
    finished: AtomicBool,
}

type Status = Arc<SessionStatus>;

impl SessionStatus {
    fn lock_snapshot(&self) -> std::sync::MutexGuard<'_, Snapshot> {
        match self.snapshot.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                eprintln!("native Rerun session status lock was poisoned: {poisoned}");
                let mut guard = poisoned.into_inner();
                guard.phase = Phase::Failed;
                if guard.recording_state == RecordingState::Recording {
                    guard.recording_state = RecordingState::Failed;
                }
                guard.error = Some(
                    "The native Rerun session state was interrupted. Restart the visualization session."
                        .into(),
                );
                guard
            }
        }
    }

    fn disable(&self) {
        let mut snapshot = self.lock_snapshot();
        if snapshot.phase != Phase::Failed {
            snapshot.phase = Phase::Disabled;
        }
        self.changed.notify_all();
    }

    fn mark_recording_finalized(&self) {
        self.lock_snapshot().recording_state = RecordingState::Finalized;
    }

    fn mark_finished(&self) {
        let _snapshot = self.lock_snapshot();
        self.finished.store(true, Ordering::Release);
        self.changed.notify_all();
    }
}

struct RerunWork {
    batch: Arc<NativeBatch>,
    skipped_batches: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputLifecycle {
    Open { target_fps: u16 },
    Closed { target_fps: u16 },
}

impl InputLifecycle {
    fn target_fps(self) -> u16 {
        match self {
            Self::Open { target_fps } | Self::Closed { target_fps } => target_fps,
        }
    }

    fn is_closed(self) -> bool {
        matches!(self, Self::Closed { .. })
    }

    fn set_target_fps(&mut self, target_fps: u16) {
        match self {
            Self::Open {
                target_fps: current,
            }
            | Self::Closed {
                target_fps: current,
            } => {
                *current = target_fps;
            }
        }
    }

    fn close(&mut self) {
        let target_fps = self.target_fps();
        *self = Self::Closed { target_fps };
    }
}

struct RerunInputState {
    pending: Option<Arc<NativeBatch>>,
    pending_piezo: Option<Arc<PiezoBatch>>,
    skipped_batches: u64,
    lifecycle: InputLifecycle,
}

struct RerunInput {
    state: Mutex<RerunInputState>,
    changed: Condvar,
    closed: Condvar,
}

impl RerunInput {
    fn new() -> Self {
        Self {
            state: Mutex::new(RerunInputState {
                pending: None,
                pending_piezo: None,
                skipped_batches: 0,
                lifecycle: InputLifecycle::Open { target_fps: 120 },
            }),
            changed: Condvar::new(),
            closed: Condvar::new(),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, RerunInputState> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                eprintln!("native Rerun input lock was poisoned: {poisoned}");
                let mut guard = poisoned.into_inner();
                guard.pending = None;
                guard.pending_piezo = None;
                guard.lifecycle.close();
                guard
            }
        }
    }

    fn publish(&self, batch: Arc<NativeBatch>) {
        let mut state = self.lock_state();
        if state.lifecycle.is_closed() {
            return;
        }
        if state.pending.replace(batch).is_some() {
            state.skipped_batches = state.skipped_batches.saturating_add(1);
        }
        self.changed.notify_one();
    }

    fn publish_piezo(&self, batch: Arc<PiezoBatch>) {
        let mut state = self.lock_state();
        if state.lifecycle.is_closed() {
            return;
        }
        state.pending_piezo = Some(batch);
        self.changed.notify_one();
    }

    fn take_piezo(&self) -> Option<Arc<PiezoBatch>> {
        let mut state = self.lock_state();
        state.pending_piezo.take()
    }

    fn take_at(&self, deadline: Instant, target_fps: u16, timeout: Duration) -> Option<RerunWork> {
        let end = Instant::now() + timeout;
        let mut state = self.lock_state();
        loop {
            if state.lifecycle.target_fps() != target_fps {
                return None;
            }
            let closed = state.lifecycle.is_closed();
            let now = Instant::now();
            if state.pending.is_some() && (now >= deadline || closed) {
                let batch = state.pending.take()?;
                return Some(RerunWork {
                    batch,
                    skipped_batches: state.skipped_batches,
                });
            }
            if closed || now >= end {
                return None;
            }
            let wake_at = if state.pending.is_some() {
                deadline.min(end)
            } else {
                end
            };
            state = match self
                .changed
                .wait_timeout(state, wake_at.saturating_duration_since(now))
            {
                Ok((state, _)) => state,
                Err(poisoned) => {
                    eprintln!("native Rerun input wait lock was poisoned: {poisoned}");
                    let (mut state, _) = poisoned.into_inner();
                    state.pending = None;
                    state.lifecycle.close();
                    state
                }
            };
        }
    }

    fn snapshot(&self) -> (usize, u64, bool, u16) {
        let state = self.lock_state();
        (
            state
                .pending
                .as_ref()
                .map_or(0, |batch| batch.retained_bytes())
                .saturating_add(
                    state
                        .pending_piezo
                        .as_ref()
                        .map_or(0, |batch| batch.retained_bytes()),
                ),
            state.skipped_batches,
            state.lifecycle.is_closed(),
            state.lifecycle.target_fps(),
        )
    }

    fn set_target_fps(&self, target_fps: u16) {
        self.lock_state().lifecycle.set_target_fps(target_fps);
        self.changed.notify_one();
    }

    fn close(&self) {
        self.lock_state().lifecycle.close();
        self.changed.notify_all();
        self.closed.notify_all();
    }

    fn wait_closed(&self, timeout: Duration) -> bool {
        let state = self.lock_state();
        match self
            .closed
            .wait_timeout_while(state, timeout, |state| !state.lifecycle.is_closed())
        {
            Ok((state, _)) => state.lifecycle.is_closed(),
            Err(poisoned) => {
                eprintln!("native Rerun close wait lock was poisoned: {poisoned}");
                let (state, _) = poisoned.into_inner();
                state.lifecycle.is_closed()
            }
        }
    }
}

pub struct NativeRerun {
    input: Arc<RerunInput>,
    status: Status,
    worker: Option<JoinHandle<()>>,
}

impl NativeRerun {
    #[cfg(test)]
    pub fn start_recording(path: PathBuf, width: u32, height: u32) -> Result<Self, String> {
        Self::start_recording_with_wake(path, width, height, SignalConfig::DEFAULT, Arc::new(|| {}))
    }

    #[cfg(test)]
    pub fn start_streaming_to_memory(
        width: u32,
        height: u32,
        sink: Arc<Mutex<Vec<LogMsg>>>,
    ) -> Result<Self, String> {
        Self::start_with_kind(
            SessionKind::Streaming {
                sink: StreamSink::Memory(sink),
            },
            width,
            height,
            SignalConfig::DEFAULT,
            Arc::new(|| {}),
        )
    }

    pub fn start_streaming_with_wake(
        width: u32,
        height: u32,
        signal: SignalConfig,
        wake: SessionWake,
    ) -> Result<Self, String> {
        Self::start_with_kind(
            SessionKind::Streaming {
                sink: StreamSink::Viewer,
            },
            width,
            height,
            signal,
            wake,
        )
    }

    pub fn start_recording_with_wake(
        path: PathBuf,
        width: u32,
        height: u32,
        signal: SignalConfig,
        wake: SessionWake,
    ) -> Result<Self, String> {
        Self::start_with_kind(SessionKind::Recording { path }, width, height, signal, wake)
    }

    fn start_with_kind(
        kind: SessionKind,
        width: u32,
        height: u32,
        signal: SignalConfig,
        wake: SessionWake,
    ) -> Result<Self, String> {
        let geometry = validate_geometry(width, height)?;
        let signal = signal.validate()?;
        let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        let recording_state = kind.recording_state();
        let status = Arc::new(SessionStatus {
            snapshot: Mutex::new(Snapshot {
                generation,
                phase: Phase::Connecting,
                session_kind: kind.clone(),
                recording_state,
                sampled_events: 0,
                skipped_batches: 0,
                queue_bytes: 0,
                error: None,
            }),
            changed: Condvar::new(),
            wake,
            finished: AtomicBool::new(false),
        });
        let input = Arc::new(RerunInput::new());
        let worker_input = input.clone();
        let worker_status = status.clone();
        let worker = match thread::Builder::new()
            .name(format!("native-rerun-{generation}"))
            .spawn(move || {
                let result = catch_unwind(AssertUnwindSafe(|| {
                    run_session(
                        worker_input.clone(),
                        worker_status.clone(),
                        kind,
                        geometry,
                        signal,
                    )
                }));
                let result = match result {
                    Ok(result) => result,
                    Err(payload) => Err(format!(
                        "native Rerun worker panicked: {}",
                        panic_payload_message(payload.as_ref())
                    )),
                };
                if let Err(error) = result {
                    worker_input.close();
                    fail(&worker_status, error);
                }
                worker_status.mark_finished();
                (worker_status.wake)();
            }) {
            Ok(spawned) => spawned,
            Err(error) => {
                return Err(format!("cannot start native Rerun worker: {error}"));
            }
        };
        Ok(Self {
            input,
            status,
            worker: Some(worker),
        })
    }

    pub fn submit(&self, batch: Arc<NativeBatch>) {
        if batch.events.len() > MAX_NATIVE_BATCH_EVENTS
            || batch.triggers.len() > MAX_NATIVE_BATCH_EVENTS
        {
            self.input.close();
            fail(
                &self.status,
                "Rerun batch exceeds the bounded event or trigger limit".into(),
            );
            return;
        }
        self.input.publish(batch);
    }

    pub fn submit_piezo(&self, batch: Arc<PiezoBatch>) {
        if batch.samples.len() > MAX_PIEZO_BATCH_SAMPLES {
            self.input.close();
            fail(
                &self.status,
                "Rerun piezo batch exceeds the bounded sample limit".into(),
            );
            return;
        }
        self.input.publish_piezo(batch);
    }

    pub fn snapshot(&self) -> Snapshot {
        let mut snapshot = self.status.lock_snapshot().clone();
        let (pending_bytes, skipped_batches, _, _) = self.input.snapshot();
        snapshot.queue_bytes = pending_bytes;
        snapshot.skipped_batches = skipped_batches;
        snapshot
    }

    #[cfg(test)]
    pub fn wait_for_samples(&self, count: u64, timeout: Duration) -> bool {
        let snapshot = self.status.lock_snapshot();
        let (snapshot, _) =
            match self
                .status
                .changed
                .wait_timeout_while(snapshot, timeout, |snapshot| {
                    snapshot.sampled_events < count && snapshot.phase != Phase::Failed
                }) {
                Ok(outcome) => outcome,
                Err(poisoned) => {
                    eprintln!("native Rerun sample wait lock was poisoned: {poisoned}");
                    poisoned.into_inner()
                }
            };
        snapshot.sampled_events >= count
    }

    pub fn request_shutdown(&self) {
        self.input.close();
        self.status.disable();
        (self.status.wake)();
    }

    pub fn is_finished(&self) -> bool {
        self.status.finished.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub fn wait_until_finished(&self, timeout: Duration) -> bool {
        let snapshot = self.status.lock_snapshot();
        let (snapshot, _) = match self
            .status
            .changed
            .wait_timeout_while(snapshot, timeout, |_| {
                !self.status.finished.load(Ordering::Acquire)
            }) {
            Ok(outcome) => outcome,
            Err(poisoned) => {
                eprintln!("native Rerun finish wait lock was poisoned: {poisoned}");
                poisoned.into_inner()
            }
        };
        drop(snapshot);
        self.is_finished()
    }

    pub fn set_target_fps(&self, target_fps: u16) {
        self.input.set_target_fps(target_fps);
    }

    pub fn shutdown(mut self) -> Snapshot {
        self.request_shutdown();
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            fail(&self.status, "native Rerun worker panicked".into());
        }
        self.snapshot()
    }
}

impl Drop for NativeRerun {
    fn drop(&mut self) {
        self.input.close();
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            eprintln!("native Rerun worker panicked during drop");
        }
    }
}

fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else {
        "unknown panic payload".to_owned()
    }
}

fn fail(status: &Status, error: String) {
    let mut snapshot = status.lock_snapshot();
    snapshot.phase = Phase::Failed;
    if snapshot.recording_state == RecordingState::Recording {
        snapshot.recording_state = RecordingState::Failed;
    }
    snapshot.error = Some(error.chars().take(512).collect());
    status.changed.notify_all();
    drop(snapshot);
    (status.wake)();
}

fn unblock_viewer_interrupt() -> std::io::Result<()> {
    crate::unix_lifecycle::signals::unblock(crate::unix_lifecycle::signals::Signal::Interrupt)
}

pub fn exec_viewer() -> ExitCode {
    let mut arguments = std::env::args_os().skip(2);
    let Some(executable) = arguments.next() else {
        eprintln!("owned viewer execution requires an executable path");
        return ExitCode::FAILURE;
    };
    if let Err(error) = unblock_viewer_interrupt() {
        eprintln!("cannot restore the viewer interrupt mask: {error}");
        return ExitCode::FAILURE;
    }
    let error = Command::new(executable).args(arguments).exec();
    eprintln!("cannot execute the owned viewer: {error}");
    ExitCode::FAILURE
}

type ViewerProcess = crate::native_cleanup_owner::ViewerLease;

struct CloseRerunInput(Arc<RerunInput>);

impl Drop for CloseRerunInput {
    fn drop(&mut self) {
        self.0.close();
    }
}

struct ViewerOwner {
    port: u16,
    failure: Arc<Mutex<Option<String>>>,
    stop: Arc<(Mutex<bool>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl ViewerOwner {
    fn start(input: Arc<RerunInput>, status: Status) -> Result<Self, String> {
        Self::from_process(ViewerProcess::start()?, input, status, FLUSH_TIMEOUT)
    }

    fn from_process(
        mut viewer: ViewerProcess,
        input: Arc<RerunInput>,
        status: Status,
        grace: Duration,
    ) -> Result<Self, String> {
        let port = viewer.port;
        let failure = Arc::new(Mutex::new(None));
        let worker_failure = Arc::clone(&failure);
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let worker_stop = Arc::clone(&stop);
        let worker = match thread::Builder::new().name("native-rerun-viewer-owner".into()).spawn(move || {
            loop {
                let presence = viewer.presence();
                let reported = match presence {
                    crate::native_cleanup_owner::ViewerPresence::Running => None,
                    crate::native_cleanup_owner::ViewerPresence::Exited => Some(
                        "Rerun viewer exited. Camera acquisition and MCAP recording remain independent."
                            .to_owned(),
                    ),
                    crate::native_cleanup_owner::ViewerPresence::Unknown(error) => Some(format!(
                        "Cannot confirm whether the Rerun viewer is running: {error}. Camera acquisition and MCAP recording remain independent."
                    )),
                };
                if let Some(error) = reported {
                    let mut failure_guard = match worker_failure.lock() {
                        Ok(guard) => guard,
                        Err(poisoned) => {
                            eprintln!("native Rerun viewer failure lock was poisoned: {poisoned}");
                            poisoned.into_inner()
                        }
                    };
                    *failure_guard = Some(error.clone());
                    drop(failure_guard);
                    input.close();
                    fail(&status, error);
                    break;
                }
                let stopping_now = match worker_stop.0.lock() {
                    Ok(guard) => *guard,
                    Err(poisoned) => {
                        eprintln!("native Rerun viewer stop lock was poisoned: {poisoned}");
                        *poisoned.into_inner()
                    }
                };
                if stopping_now {
                    break;
                }
                if input.wait_closed(Duration::from_millis(100)) {
                    let stopping = match worker_stop.0.lock() {
                        Ok(guard) => guard,
                        Err(poisoned) => {
                            eprintln!("native Rerun viewer stop lock was poisoned: {poisoned}");
                            poisoned.into_inner()
                        }
                    };
                    match worker_stop
                        .1
                        .wait_timeout_while(stopping, grace, |stopping| !*stopping)
                    {
                        Ok((_guard, _)) => {}
                        Err(poisoned) => {
                            eprintln!(
                                "native Rerun viewer shutdown wait lock was poisoned: {poisoned}"
                            );
                        }
                    }
                    break;
                }
            }
            if let Err(error) = viewer.stop() {
                fail(&status, error.into());
            }
        }) {
            Ok(spawned) => spawned,
            Err(error) => {
                return Err(format!("cannot start owned viewer cleanup: {error}"));
            }
        };
        Ok(Self {
            port,
            failure,
            stop,
            worker: Some(worker),
        })
    }

    fn failure(&self) -> Option<String> {
        match self.failure.lock() {
            Ok(failure) => failure.clone(),
            Err(poisoned) => {
                eprintln!("native Rerun viewer failure lock was poisoned: {poisoned}");
                poisoned.into_inner().clone()
            }
        }
    }

    fn stop(&mut self) {
        match self.stop.0.lock() {
            Ok(mut stop) => *stop = true,
            Err(poisoned) => {
                eprintln!("native Rerun viewer stop lock was poisoned: {poisoned}");
                *poisoned.into_inner() = true;
            }
        }
        self.stop.1.notify_all();
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            eprintln!("native Rerun viewer owner thread panicked during shutdown");
        }
    }
}

impl Drop for ViewerOwner {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_session(
    input: Arc<RerunInput>,
    status: Status,
    kind: SessionKind,
    geometry: SensorGeometry,
    signal: SignalConfig,
) -> Result<(), String> {
    let live = matches!(kind, SessionKind::Streaming { .. });
    let (reservation, file_sink, mut viewer, sinks): SessionSinks = match &kind {
        SessionKind::Recording { path } => {
            let reservation = reserve_rrd(path)?;
            let file_sink = NativeRrdSink::open(path)?;
            let sink: Box<dyn LogSink> = Box::new(file_sink.clone());
            (Some(reservation), Some(file_sink), None, vec![sink])
        }
        SessionKind::Streaming {
            sink: StreamSink::Viewer,
        } => {
            let viewer = ViewerOwner::start(Arc::clone(&input), Arc::clone(&status))?;
            let uri = format!("rerun+http://127.0.0.1:{}/proxy", viewer.port)
                .parse::<rerun::external::re_uri::ProxyUri>()
                .map_err(|error| format!("invalid Rerun receiver URI: {error}"))?;
            let grpc: Box<dyn LogSink> = Box::new(GrpcSink::new(uri));
            (None, None, Some(viewer), vec![grpc])
        }
        #[cfg(test)]
        SessionKind::Streaming {
            sink: StreamSink::Memory(messages),
        } => {
            let sink: Box<dyn LogSink> = Box::new(MemoryRerunSink(Arc::clone(messages)));
            (None, None, None, vec![sink])
        }
    };
    let builder = RecordingStreamBuilder::new("prophesee_capture")
        .with_blueprint(make_blueprint(live, signal))
        .batcher_config(ChunkBatcherConfig {
            flush_num_bytes: 1024 * 1024,
            max_bytes_in_flight: RERUN_PIPELINE_BYTES,
            ..ChunkBatcherConfig::DEFAULT
        });
    let rec = builder
        .set_sinks(sinks)
        .map_err(|error| format!("cannot create native Rerun stream: {error}"))?;
    let _close_input = CloseRerunInput(Arc::clone(&input));
    let mut projection = Projection::new(geometry, signal)?;
    log_signal_static(&rec, projection.signals.config())?;
    rec.log_static("events/xy_time", &ViewCoordinates::RDF())
        .map_err(|error| format!("cannot set live XY-time 3D view coordinates: {error}"))?;
    rec.log_static(
        "analysis/provenance",
        &TextLog::new(format!(
            "Live native camera projection at {}x{} from a {}x{} sensor. MCAP remains the full event/trigger record. Views are sampled, replace-latest batches may be skipped, and viewer acknowledgement is unavailable. Contact metadata is not inferred. Piezo pin voltage, when present, uses the separate piezo_device_time_us device clock and is not aligned to sensor time.",
            projection.display_width,
            projection.display_height,
            geometry.width(),
            geometry.height()
        )),
    )
    .map_err(|error| format!("cannot log Rerun provenance: {error}"))?;
    let started = Instant::now();
    let mut cadence = DisplayCadence::new(120, started);
    loop {
        if started.elapsed() >= SESSION_STOP_THRESHOLD {
            break;
        }
        if let SessionKind::Recording { path } = &kind
            && fs::metadata(path)
                .map_err(|error| format!("cannot inspect native RRD: {error}"))?
                .len()
                >= RRD_STOP_THRESHOLD_BYTES
        {
            break;
        }
        if viewer.as_ref().and_then(ViewerOwner::failure).is_some() {
            break;
        }
        let target_fps = input.snapshot().3;
        cadence.set_target_fps(target_fps, Instant::now());
        let Some(work) = input.take_at(cadence.deadline(), target_fps, Duration::from_millis(250))
        else {
            if input.snapshot().2 {
                break;
            }
            continue;
        };
        let sampled = log_batch(&rec, &work.batch, &mut projection, work.skipped_batches)?;
        if let Some(piezo) = input.take_piezo() {
            log_piezo_batch(&rec, &piezo)?;
        }
        cadence.published(Instant::now());
        let mut snapshot = status.lock_snapshot();
        snapshot.sampled_events = snapshot.sampled_events.saturating_add(sampled as u64);
        status.changed.notify_all();
    }
    input.close();
    if let Some(piezo) = input.take_piezo() {
        log_piezo_batch(&rec, &piezo)?;
    }
    if projection.origin_us.is_none() {
        rec.log_static(
            "events/window/status",
            &TextLog::new("Empty session. No sensor timestamps or rate coverage observed."),
        )
        .map_err(|error| format!("cannot log empty Rerun session: {error}"))?;
    }
    rec.flush_with_timeout(FLUSH_TIMEOUT)
        .map_err(|error| format!("native Rerun flush failed: {error}"))?;
    drop(rec);
    if let (SessionKind::Recording { path }, Some(marker), Some(sink)) =
        (&kind, reservation.as_deref(), file_sink)
    {
        finalize_rrd(path, marker, sink.finish())?;
        status.mark_recording_finalized();
    }
    if let Some(viewer) = viewer.as_mut() {
        viewer.stop();
    }
    if let Some(error) = viewer.as_ref().and_then(ViewerOwner::failure) {
        return Err(error);
    }
    status.disable();
    Ok(())
}

fn validate_geometry(width: u32, height: u32) -> Result<SensorGeometry, String> {
    SensorGeometry::new_bounded(width, height, RERUN_PROJECTION_SENSOR_BOUNDS).map_err(|error| {
        format!("sensor geometry {width}x{height} exceeds bounded visualization limits: {error}")
    })
}

struct Projection {
    geometry: SensorGeometry,
    display_width: usize,
    display_height: usize,
    last_on: Vec<u64>,
    last_off: Vec<u64>,
    seen_on: Vec<u8>,
    seen_off: Vec<u8>,
    counts: Vec<[u32; 2]>,
    ages: Vec<[f32; 2]>,
    activity: Vec<u8>,
    age_image: Vec<u8>,
    signals: SignalAccumulator,
    signal_last_log_us: Option<u64>,
    signal_started: bool,
    history: VecDeque<NativeEvent>,
    origin_us: Option<u64>,
    coverage_start_us: Option<u64>,
    previous_time_us: Option<u64>,
    skipped_batches: u64,
    xy_anchor_us: Option<u64>,
}

impl Projection {
    fn new(geometry: SensorGeometry, signal: SignalConfig) -> Result<Self, String> {
        let signals = SignalAccumulator::new(geometry.width(), geometry.height(), signal)?;
        let pixels = geometry
            .pixel_count_usize()
            .map_err(|error| format!("native Rerun sensor pixels overflow: {error}"))?;
        let display_width = geometry.width() as usize;
        let display_height = geometry.height() as usize;
        let display_pixels = pixels;
        let estimated =
            Self::estimated_allocation(pixels, display_pixels, signals.config().retained_bytes());
        if estimated > MAX_PROJECTION_MEMORY_BYTES {
            return Err(format!(
                "native Rerun projection would retain {estimated} bytes, exceeding the {MAX_PROJECTION_MEMORY_BYTES} byte limit"
            ));
        }
        let last_on = filled_vec(pixels, 0_u64)?;
        let last_off = filled_vec(pixels, 0_u64)?;
        let seen_on = filled_vec(pixels, 0_u8)?;
        let seen_off = filled_vec(pixels, 0_u8)?;
        let counts = filled_vec(display_pixels, [0_u32; 2])?;
        let ages = filled_vec(display_pixels, [0.0_f32; 2])?;
        let activity_bytes = display_pixels
            .checked_mul(3)
            .ok_or_else(|| "native Rerun activity image size overflow".to_owned())?;
        let activity = filled_vec(activity_bytes, 0_u8)?;
        let age_image = filled_vec(activity_bytes, 0_u8)?;
        Ok(Self {
            geometry,
            display_width,
            display_height,
            last_on,
            last_off,
            seen_on,
            seen_off,
            counts,
            ages,
            activity,
            age_image,
            signals,
            signal_last_log_us: None,
            signal_started: false,
            history: VecDeque::new(),
            origin_us: None,
            coverage_start_us: None,
            previous_time_us: None,
            skipped_batches: 0,
            xy_anchor_us: None,
        })
    }

    fn estimated_allocation(
        sensor_pixels: usize,
        display_pixels: usize,
        signal_retained_bytes: usize,
    ) -> usize {
        size_of::<Self>()
            .saturating_add(sensor_pixels.saturating_mul(2 * size_of::<u64>()))
            .saturating_add(sensor_pixels.saturating_mul(2))
            .saturating_add(display_pixels.saturating_mul(2 * size_of::<[u32; 2]>()))
            .saturating_add(display_pixels.saturating_mul(2 * size_of::<[f32; 2]>()))
            .saturating_add(display_pixels.saturating_mul(6))
            .saturating_add(MAX_NATIVE_BATCH_EVENTS.saturating_mul(size_of::<NativeEvent>()))
            .saturating_add(signal_retained_bytes)
    }

    #[cfg(test)]
    fn retained_bytes(&self) -> usize {
        size_of::<Self>()
            .saturating_add(self.last_on.capacity().saturating_mul(size_of::<u64>()))
            .saturating_add(self.last_off.capacity().saturating_mul(size_of::<u64>()))
            .saturating_add(self.seen_on.capacity())
            .saturating_add(self.seen_off.capacity())
            .saturating_add(self.counts.capacity().saturating_mul(size_of::<[u32; 2]>()))
            .saturating_add(self.ages.capacity().saturating_mul(size_of::<[f32; 2]>()))
            .saturating_add(self.activity.capacity())
            .saturating_add(self.age_image.capacity())
            .saturating_add(self.signals.config().retained_bytes())
            .saturating_add(
                self.history
                    .capacity()
                    .saturating_mul(size_of::<NativeEvent>()),
            )
    }
}

fn display_index(
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    display_width: usize,
    display_height: usize,
) -> usize {
    (y * display_height / height) * display_width + x * display_width / width
}

fn filled_vec<T: Clone>(length: usize, value: T) -> Result<Vec<T>, String> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(length)
        .map_err(|error| format!("cannot reserve native Rerun projection buffer: {error}"))?;
    values.resize(length, value);
    Ok(values)
}

fn play_state(live: bool) -> PlayState {
    if live {
        PlayState::Following
    } else {
        PlayState::Paused
    }
}

fn make_blueprint(live: bool, signal_config: SignalConfig) -> Blueprint {
    let overview = Horizontal::new([
        Spatial2DView::new("ON / OFF event activity (last 10 ms)")
            .with_origin("events/activity")
            .with_contents(["/events/activity"])
            .into(),
        Vertical::new([
            TimeSeriesView::new("Event rate (Hz)")
                .with_origin("events/temporal/rates")
                .with_contents(["events/temporal/rates/**"])
                .into(),
            TimeSeriesView::new("Trigger edges")
                .with_origin("triggers/edges")
                .with_contents(["triggers/edges/**"])
                .into(),
        ])
        .with_row_shares([1.0, 1.0])
        .into(),
    ])
    .with_column_shares([2.4, 1.0])
    .with_name("Overview");
    let signal = Vertical::new([
        Horizontal::new([
            Spatial2DView::new(format!(
                "Polarity balance · {} · {} cells",
                signal_config.window_text(),
                signal_config.grid_text()
            ))
            .with_origin("signals/field")
            .with_contents(["signals/field/**"])
            .into(),
            Spatial2DView::new("ON−OFF dipole compass · sensor pixels")
                .with_origin("signals/dipole")
                .with_contents(["signals/dipole/**"])
                .into(),
        ])
        .with_column_shares([2.0, 1.0])
        .with_name("Polarity field and dipole")
        .into(),
        Horizontal::new([
            TimeSeriesView::new("Dipole magnitude and angle (px, deg)")
                .with_origin("signals/temporal")
                .with_contents([
                    "signals/temporal/dipole_magnitude_px",
                    "signals/temporal/dipole_angle_deg",
                ])
                .into(),
            TimeSeriesView::new("Polarity balance (−1 OFF to +1 ON)")
                .with_origin("signals/temporal")
                .with_contents(["signals/temporal/balance"])
                .into(),
            TimeSeriesView::new("Event-cloud centroid, axis and anisotropy")
                .with_origin("signals/temporal")
                .with_contents([
                    "signals/temporal/centroid_x_px",
                    "signals/temporal/centroid_y_px",
                    "signals/temporal/axis_deg",
                    "signals/temporal/anisotropy",
                ])
                .into(),
        ])
        .with_column_shares([1.0, 0.8, 1.2])
        .with_name("Dipole, balance and shape")
        .into(),
        Horizontal::new([
            TimeSeriesView::new("Coverage: complete windows and observed bins")
                .with_origin("signals/temporal")
                .with_contents([
                    "signals/temporal/coverage_complete",
                    "signals/temporal/observed_bins",
                ])
                .into(),
            TimeSeriesView::new("Polarity-gradient mean (balance per cell)")
                .with_origin("signals/temporal")
                .with_contents([
                    "signals/temporal/gradient_mean_magnitude",
                    "signals/temporal/gradient_mean_angle_deg",
                ])
                .into(),
        ])
        .with_column_shares([1.0, 1.0])
        .with_name("Coverage and gradient mean")
        .into(),
        TextLogView::new("Signal definitions, coverage and limits")
            .with_origin("signals")
            .with_contents(["signals/info", "signals/status"])
            .into(),
    ])
    .with_name("Signal");
    let polarity = Horizontal::new([
        Spatial2DView::new("ON events")
            .with_origin("events/activity_on")
            .with_contents(["/events/activity_on"])
            .into(),
        Spatial2DView::new("OFF events")
            .with_origin("events/activity_off")
            .with_contents(["/events/activity_off"])
            .into(),
    ])
    .with_name("Polarity");
    let age = Vertical::new([
        Spatial2DView::new("Last event age (last 10 ms)")
            .with_origin("events/age")
            .with_contents(["/events/age"])
            .into(),
        Horizontal::new([
            Spatial2DView::new("ON event age (ms)")
                .with_origin("events/age_on_ms")
                .with_contents(["/events/age_on_ms"])
                .into(),
            Spatial2DView::new("OFF event age (ms)")
                .with_origin("events/age_off_ms")
                .with_contents(["/events/age_off_ms"])
                .into(),
        ])
        .into(),
    ])
    .with_row_shares([1.3, 1.0])
    .with_name("Age");
    let timing = Vertical::new([
        TimeSeriesView::new("Event rate (Hz)")
            .with_origin("events/temporal/rates")
            .with_contents(["events/temporal/rates/**"])
            .into(),
        TimeSeriesView::new("Trigger edges")
            .with_origin("triggers/edges")
            .with_contents(["triggers/edges/**"])
            .into(),
        Spatial3DView::new("Events around rising trigger (relative ms)")
            .with_origin("events/xy_time")
            .with_contents(["/events/xy_time"])
            .into(),
    ])
    .with_row_shares([1.0, 1.0, 2.0])
    .with_name("Timing");
    let contact = Vertical::new([
        TimeSeriesView::new("Piezo pin voltage (mV, device clock)")
            .with_origin("piezo/voltage_mv")
            .with_contents(["piezo/voltage_mv"])
            .into(),
        TextLogView::new("Piezo status")
            .with_origin("piezo/status")
            .with_contents(["piezo/status"])
            .into(),
    ])
    .with_row_shares([2.0, 1.0])
    .with_name("Contact");
    let diagnostics = Vertical::new([
        TextLogView::new("Session provenance")
            .with_origin("analysis/provenance")
            .with_contents(["/analysis/provenance"])
            .into(),
        TextLogView::new("Window coverage")
            .with_origin("events/window/status")
            .with_contents(["/events/window/status"])
            .into(),
        TextLogView::new("Trigger markers")
            .with_origin("triggers/markers")
            .with_contents(["/triggers/markers"])
            .into(),
        TextLogView::new("Trigger alignment status")
            .with_origin("events/xy_time/status")
            .with_contents(["/events/xy_time/status"])
            .into(),
    ])
    .with_name("Diagnostics");
    Blueprint::new(Tabs::new([
        overview.into(),
        signal.into(),
        polarity.into(),
        age.into(),
        timing.into(),
        contact.into(),
        diagnostics.into(),
    ]))
    .with_auto_layout(false)
    .with_auto_views(false)
    .with_blueprint_panel(BlueprintPanel::new().with_state(PanelState::Expanded))
    .with_selection_panel(SelectionPanel::new().with_state(PanelState::Expanded))
    .with_time_panel(
        TimePanel::new()
            .with_state(PanelState::Expanded)
            .with_timeline(TIMELINE)
            .with_play_state(play_state(live)),
    )
}

fn sampled_points(batch: &NativeBatch) -> (Vec<[f32; 2]>, Vec<[f32; 2]>) {
    let sample = |on: bool| {
        let count = batch.events.iter().filter(|event| event.on == on).count();
        batch
            .events
            .iter()
            .filter(|event| event.on == on)
            .step_by(count.div_ceil(MAX_POINTS_PER_POLARITY).max(1))
            .take(MAX_POINTS_PER_POLARITY)
            .map(|event| [f32::from(event.x), f32::from(event.y)])
            .collect()
    };
    (sample(true), sample(false))
}

#[allow(clippy::too_many_arguments)]
fn log_age_layer(
    rec: &RecordingStream,
    now: u64,
    on: bool,
    last: &[u64],
    seen: &[u8],
    width: usize,
    height: usize,
    display_width: usize,
    display_height: usize,
    ages: &mut [[f32; 2]],
) -> Result<(), String> {
    let seen_count = seen.iter().filter(|value| **value != 0).count();
    let stride = seen_count.div_ceil(MAX_POINTS_PER_POLARITY).max(1);
    let sample_capacity = seen_count.div_ceil(stride).min(MAX_POINTS_PER_POLARITY);
    let mut positions = Vec::with_capacity(sample_capacity);
    let mut labels = Vec::with_capacity(sample_capacity);
    let mut colors = Vec::with_capacity(sample_capacity);
    let mut seen_index = 0_usize;
    for (index, time) in last.iter().enumerate() {
        if !seen.get(index).is_some_and(|value| *value != 0) {
            continue;
        }
        let age = now.saturating_sub(*time);
        let pixel = display_index(
            index % width,
            index / width,
            width,
            height,
            display_width,
            display_height,
        );
        let brightness = (1.0 - age as f32 / DISPLAY_WINDOW_US as f32).clamp(0.0, 1.0);
        let channel = usize::from(!on);
        if let Some(age_pair) = ages.get_mut(pixel)
            && let Some(slot) = age_pair.get_mut(channel)
        {
            *slot = (*slot).max(brightness);
        }
        if seen_index.is_multiple_of(stride) && positions.len() < MAX_POINTS_PER_POLARITY {
            positions.push([(index % width) as f32, (index / width) as f32]);
            labels.push(format!(
                "{} age {:.3} ms",
                if on { "ON" } else { "OFF" },
                age as f64 / 1000.0
            ));
            colors.push(if age <= DISPLAY_WINDOW_US {
                if on {
                    Color::from_rgb(255, 165, 0)
                } else {
                    Color::from_rgb(0, 210, 255)
                }
            } else {
                Color::from_rgb(105, 105, 105)
            });
        }
        seen_index += 1;
    }
    rec.log(
        if on {
            "events/age_on_ms"
        } else {
            "events/age_off_ms"
        },
        &Points2D::new(positions)
            .with_colors(colors)
            .with_labels(labels),
    )
    .map_err(|error| error.to_string())
}

fn log_signal(
    rec: &RecordingStream,
    state: &mut Projection,
    now_us: u64,
    relative_us: i64,
) -> Result<(), String> {
    let due = state
        .signal_last_log_us
        .is_none_or(|last| now_us.saturating_sub(last) >= state.signals.config().window_us);
    if !due {
        return Ok(());
    }
    state.signal_last_log_us = Some(now_us);
    let frame = state.signals.frame_at(now_us)?;
    if !frame.complete && !state.signal_started {
        return Ok(());
    }
    let width = state.geometry.width();
    let height = state.geometry.height();
    if log_signal_frame(rec, &frame, relative_us, width, height)? {
        state.signal_started = true;
    }
    Ok(())
}

fn log_piezo_batch(rec: &RecordingStream, batch: &PiezoBatch) -> Result<(), String> {
    for sample in &batch.samples {
        let device_us = i64::try_from(sample.device_us)
            .map_err(|error| format!("piezo device time exceeds Rerun range: {error}"))?;
        rec.set_time_sequence(PIEZO_TIMELINE, device_us);
        let pin_mv = f32::from(sample.raw) / 65_535.0 * 3_300.0;
        rec.log("piezo/voltage_mv", &Scalars::new([pin_mv]))
            .map_err(|error| error.to_string())?;
    }
    rec.log(
        "piezo/status",
        &TextLog::new(format!(
            "samples={}; timeline=piezo_device_time_us (device clock, not aligned to sensor_time_rel_us); pin_mv assumes 3300 mV ADC reference with no divider applied",
            batch.samples.len()
        )),
    )
    .map_err(|error| error.to_string())?;
    Ok(())
}

fn log_batch(
    rec: &RecordingStream,
    batch: &NativeBatch,
    state: &mut Projection,
    skipped: u64,
) -> Result<usize, String> {
    if batch.events.len() > MAX_NATIVE_BATCH_EVENTS
        || batch.triggers.len() > MAX_NATIVE_BATCH_EVENTS
    {
        return Err("native Rerun batch exceeds the bounded event or trigger limit".into());
    }
    if batch
        .events
        .windows(2)
        .any(|pair| matches!(pair, [left, right] if right.t_us < left.t_us))
        || batch
            .triggers
            .windows(2)
            .any(|pair| matches!(pair, [left, right] if right.t_us < left.t_us))
    {
        return Err("native sensor timestamps are unordered".into());
    }
    let first = match batch
        .events
        .first()
        .map(|event| event.t_us)
        .into_iter()
        .chain(batch.triggers.first().map(|trigger| trigger.t_us))
        .min()
    {
        Some(first) => first,
        None => batch.sensor_clock_us,
    };
    let origin = *state.origin_us.get_or_insert(first);
    let now = batch
        .events
        .last()
        .map(|event| event.t_us)
        .into_iter()
        .chain(batch.triggers.last().map(|trigger| trigger.t_us))
        .fold(batch.sensor_clock_us, u64::max);
    if state
        .previous_time_us
        .is_some_and(|previous| now < previous)
    {
        return Err("native sensor clock regressed during visualization".into());
    }
    state.coverage_start_us.get_or_insert(first);
    if skipped > state.skipped_batches {
        state.coverage_start_us = Some(now);
    }
    for event in &batch.events {
        if !state.geometry.contains(event.x, event.y) {
            return Err("event coordinate exceeds sensor geometry".into());
        }
        let (x, y) = (usize::from(event.x), usize::from(event.y));
        let index = y * state.geometry.width() as usize + x;
        state.signals.observe(*event)?;
        if event.on {
            if let Some(last_on) = state.last_on.get_mut(index) {
                *last_on = event.t_us;
            } else {
                return Err("native Rerun event index exceeds sensor geometry".into());
            }
            if let Some(seen_on) = state.seen_on.get_mut(index) {
                *seen_on = 1;
            }
        } else {
            if let Some(last_off) = state.last_off.get_mut(index) {
                *last_off = event.t_us;
            } else {
                return Err("native Rerun event index exceeds sensor geometry".into());
            }
            if let Some(seen_off) = state.seen_off.get_mut(index) {
                *seen_off = 1;
            }
        }
        state.history.push_back(*event);
        if state.history.len() > MAX_NATIVE_BATCH_EVENTS
            && let Some(old) = state.history.pop_front()
            && now.saturating_sub(old.t_us) < DISPLAY_WINDOW_US
        {
            state.coverage_start_us = Some(now);
        }
    }
    while state
        .history
        .front()
        .is_some_and(|event| now.saturating_sub(event.t_us) >= XYT_WINDOW_US)
    {
        state.history.pop_front();
    }
    let relative = |time: u64| -> Result<i64, String> {
        i64::try_from(
            time.checked_sub(origin)
                .ok_or_else(|| "sensor time precedes the observed origin".to_string())?,
        )
        .map_err(|error| format!("relative sensor time exceeds Rerun range: {error}"))
    };
    for trigger in &batch.triggers {
        if trigger.rising {
            state.xy_anchor_us = Some(trigger.t_us);
        }
        rec.set_time_sequence(TIMELINE, relative(trigger.t_us)?);
        let edge = if trigger.rising { "rising" } else { "falling" };
        rec.log(format!("triggers/edges/{edge}"), &Scalars::new([1.0]))
            .map_err(|error| error.to_string())?;
        rec.log(
            "triggers/markers",
            &TextLog::new(format!(
                "sensor_time_us={} channel={} edge={edge}",
                trigger.t_us, trigger.id
            )),
        )
        .map_err(|error| error.to_string())?;
    }
    let relative_now = relative(now)?;
    rec.set_time_sequence(TIMELINE, relative_now);
    log_signal(rec, state, now, relative_now)?;
    let width = state.geometry.width() as usize;
    let height = state.geometry.height() as usize;
    let display_width = state.display_width;
    let display_height = state.display_height;
    state.counts.fill([0, 0]);
    state.ages.fill([0.0, 0.0]);
    let mut on_count = 0_u64;
    let mut off_count = 0_u64;
    for event in &state.history {
        if now.saturating_sub(event.t_us) < DISPLAY_WINDOW_US {
            let index = display_index(
                event.x as usize,
                event.y as usize,
                width,
                height,
                display_width,
                display_height,
            );
            if let Some(counts) = state.counts.get_mut(index)
                && let Some(slot) = counts.get_mut(usize::from(!event.on))
            {
                *slot = slot.saturating_add(1);
            }
            if event.on {
                on_count += 1;
            } else {
                off_count += 1;
            }
        }
    }
    log_age_layer(
        rec,
        now,
        true,
        &state.last_on,
        &state.seen_on,
        width,
        height,
        display_width,
        display_height,
        &mut state.ages,
    )?;
    log_age_layer(
        rec,
        now,
        false,
        &state.last_off,
        &state.seen_off,
        width,
        height,
        display_width,
        display_height,
        &mut state.ages,
    )?;
    let rgb = |on: f32, off: f32| {
        [
            (on * 255.0).round() as u8,
            (on * 165.0 + off * 210.0).min(255.0).round() as u8,
            (off * 255.0).round() as u8,
        ]
    };
    for (pixel, counts) in state
        .activity
        .as_chunks_mut::<3>()
        .0
        .iter_mut()
        .zip(state.counts.iter())
    {
        let [on_count, off_count] = *counts;
        pixel.copy_from_slice(&rgb(
            (on_count as f32).ln_1p() / 255.0_f32.ln_1p(),
            (off_count as f32).ln_1p() / 255.0_f32.ln_1p(),
        ));
    }
    for (pixel, ages) in state
        .age_image
        .as_chunks_mut::<3>()
        .0
        .iter_mut()
        .zip(state.ages.iter())
    {
        let [on_age, off_age] = *ages;
        pixel.copy_from_slice(&rgb(on_age, off_age));
    }
    for (path, pixels) in [
        ("events/activity", state.activity.as_slice()),
        ("events/age", state.age_image.as_slice()),
    ] {
        rec.log(
            path,
            &Image::from_rgb24(pixels, [display_width as u32, display_height as u32]),
        )
        .map_err(|error| error.to_string())?;
    }
    let (on, off) = sampled_points(batch);
    let sampled = on.len() + off.len();
    for (path, points, color) in [
        ("events/activity_on", on, Color::from_rgb(255, 165, 0)),
        ("events/activity_off", off, Color::from_rgb(0, 210, 255)),
    ] {
        let len = points.len();
        rec.log(
            path,
            &Points2D::new(points).with_colors(std::iter::repeat_n(color, len)),
        )
        .map_err(|error| error.to_string())?;
    }
    let xy = state
        .history
        .iter()
        .filter(|event| {
            state
                .xy_anchor_us
                .is_some_and(|anchor| event.t_us.abs_diff(anchor) <= XYT_WINDOW_US / 2)
        })
        .collect::<Vec<_>>();
    let xy = xy
        .iter()
        .step_by(xy.len().div_ceil(MAX_POINTS_PER_POLARITY).max(1))
        .take(MAX_POINTS_PER_POLARITY)
        .collect::<Vec<_>>();
    if let Some(anchor) = state.xy_anchor_us {
        let positions = xy
            .iter()
            .map(|event| {
                [
                    event.x as f32,
                    event.y as f32,
                    (i128::from(event.t_us) - i128::from(anchor)) as f32 / 1000.0,
                ]
            })
            .collect::<Vec<_>>();
        let colors = xy
            .iter()
            .map(|event| {
                if event.on {
                    Color::from_rgb(255, 165, 0)
                } else {
                    Color::from_rgb(0, 210, 255)
                }
            })
            .collect::<Vec<_>>();
        rec.log(
            "events/xy_time",
            &Points3D::new(positions).with_colors(colors),
        )
        .map_err(|error| error.to_string())?;
        rec.log("events/xy_time/status", &TextLog::new(format!("rising_trigger_sensor_time_us={anchor}; sampled_points={}; slab_us={XYT_WINDOW_US}; no contact label inferred", xy.len()))).map_err(|error| error.to_string())?;
    } else {
        rec.log("events/xy_time", &Points3D::clear_fields())
            .map_err(|error| error.to_string())?;
        rec.log(
            "events/xy_time/status",
            &TextLog::new("No rising trigger observed. XY-time contact alignment is unavailable."),
        )
        .map_err(|error| error.to_string())?;
    }
    let complete = state
        .coverage_start_us
        .is_some_and(|start| now.saturating_sub(start) >= DISPLAY_WINDOW_US);
    for (name, count) in [
        ("total", on_count + off_count),
        ("on", on_count),
        ("off", off_count),
    ] {
        rec.log(
            format!("events/window/{name}_events"),
            &Scalars::new([count as f64]),
        )
        .map_err(|error| error.to_string())?;
        for parent in ["signals/rates", "events/temporal/rates"] {
            let value = if complete {
                Scalars::new([count as f64 * 1_000_000.0 / DISPLAY_WINDOW_US as f64])
            } else {
                Scalars::clear_fields()
            };
            rec.log(format!("{parent}/{name}_hz"), &value)
                .map_err(|error| error.to_string())?;
        }
    }
    let balance = if complete && on_count + off_count > 0 {
        Scalars::new([(on_count as f64 - off_count as f64) / (on_count + off_count) as f64])
    } else {
        Scalars::clear_fields()
    };
    rec.log("events/temporal/polarity_balance", &balance)
        .map_err(|error| error.to_string())?;
    rec.log(
        "events/window/coverage_complete",
        &Scalars::new([if complete { 1.0 } else { 0.0 }]),
    )
    .map_err(|error| error.to_string())?;
    rec.log("events/window/status", &TextLog::new(format!("window_us={DISPLAY_WINDOW_US}; coverage={}; skipped_batches={skipped}; derived visualization, not the complete record", if complete { "complete" } else { "partial or skipped; rates unavailable" }))).map_err(|error| error.to_string())?;
    state.previous_time_us = Some(now);
    state.skipped_batches = skipped;
    Ok(sampled)
}

fn reserve_rrd(path: &Path) -> Result<PathBuf, String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create RRD directory: {error}"))?;
    }
    let output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| format!("cannot exclusively reserve RRD {}: {error}", path.display()))?;
    let mut marker_name = path.as_os_str().to_os_string();
    marker_name.push(".INCOMPLETE.txt");
    let marker = PathBuf::from(marker_name);
    let mut file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker)
    {
        Ok(file) => file,
        Err(error) => {
            let cleanup = match fs::remove_file(path) {
                Ok(()) => String::new(),
                Err(cleanup_error) => {
                    format!("; reserved RRD cleanup failed: {cleanup_error}")
                }
            };
            return Err(format!(
                "cannot exclusively reserve RRD marker: {error}{cleanup}"
            ));
        }
    };
    output
        .sync_all()
        .and_then(|()| file.write_all(b"This derived Rerun recording is not finalized.\n"))
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("cannot sync RRD reservation: {error}"))?;
    if let Some(parent) = path.parent() {
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| error.to_string())?;
    }
    Ok(marker)
}

const MAX_RRD_FOOTER_BYTES: u64 = 16 * 1024 * 1024;
const MAX_RRD_VALIDATION_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Clone)]
struct NativeRrdSink(Arc<Mutex<NativeRrdWriter>>);

struct NativeRrdWriter {
    state: RrdWriterState,
}

enum RrdWriterState {
    Writing(Encoder<File>),
    Finished,
    Failed(String),
}

impl RrdWriterState {
    fn failure(&self) -> Option<&str> {
        match self {
            Self::Failed(error) => Some(error),
            Self::Writing(_) | Self::Finished => None,
        }
    }
}

impl NativeRrdSink {
    fn open(path: &Path) -> Result<Self, String> {
        let file = OpenOptions::new()
            .write(true)
            .open(path)
            .map_err(|error| format!("cannot open reserved native RRD: {error}"))?;
        let encoder = Encoder::new_eager(
            CrateVersion::LOCAL,
            EncodingOptions::PROTOBUF_COMPRESSED,
            file,
        )
        .map_err(|error| format!("cannot initialize native RRD encoder: {error}"))?;
        Ok(Self(Arc::new(Mutex::new(NativeRrdWriter {
            state: RrdWriterState::Writing(encoder),
        }))))
    }

    fn finish(&self) -> Result<(), String> {
        let mut state = match self.0.lock() {
            Ok(state) => state,
            Err(poisoned) => {
                eprintln!("native RRD writer lock was poisoned: {poisoned}");
                let mut state = poisoned.into_inner();
                state.reject("native RRD writer lock was poisoned".into());
                match state.state.failure() {
                    Some(error) => return Err(error.to_owned()),
                    None => return Err("native RRD writer lock was poisoned".into()),
                }
            }
        };
        if let Some(error) = state.state.failure() {
            return Err(error.to_owned());
        }
        if matches!(&state.state, RrdWriterState::Finished) {
            return Ok(());
        }
        let mut encoder = match std::mem::replace(&mut state.state, RrdWriterState::Finished) {
            RrdWriterState::Writing(encoder) => encoder,
            RrdWriterState::Failed(error) => {
                state.state = RrdWriterState::Failed(error.clone());
                return Err(error);
            }
            RrdWriterState::Finished => return Ok(()),
        };
        let result = encoder
            .finish()
            .and_then(|()| encoder.flush_blocking())
            .map_err(|error| format!("native RRD finish failed: {error}"));
        let close = encoder
            .into_inner()
            .map(drop)
            .map_err(|error| format!("cannot close native RRD encoder: {error}"));
        let result = result.and(close);
        if let Err(error) = &result {
            state.state = RrdWriterState::Failed(error.clone());
        }
        result
    }
}

impl NativeRrdWriter {
    fn reject(&mut self, error: String) {
        if let RrdWriterState::Failed(_) = self.state {
            return;
        }
        let previous = std::mem::replace(&mut self.state, RrdWriterState::Failed(error));
        if let RrdWriterState::Writing(encoder) = previous
            && let Err(close_error) = encoder.into_inner()
        {
            eprintln!("native RRD encoder could not be closed after failure: {close_error}");
        }
    }
}

#[cfg(test)]
struct MemoryRerunSink(Arc<Mutex<Vec<LogMsg>>>);

#[cfg(test)]
impl LogSink for MemoryRerunSink {
    fn send(&self, message: LogMsg) {
        if let Ok(mut messages) = self.0.lock() {
            messages.push(message);
        }
    }

    fn flush_blocking(&self, _timeout: Duration) -> Result<(), SinkFlushError> {
        Ok(())
    }

    fn defers_finalization_to_shutdown(&self) -> bool {
        true
    }
}

impl LogSink for NativeRrdSink {
    fn send(&self, message: LogMsg) {
        let mut state = match self.0.lock() {
            Ok(state) => state,
            Err(poisoned) => {
                eprintln!("native RRD writer lock was poisoned: {poisoned}");
                let mut state = poisoned.into_inner();
                state.reject("native RRD writer lock was poisoned".into());
                return;
            }
        };
        if state.state.failure().is_some() {
            return;
        }
        let result = match &mut state.state {
            RrdWriterState::Writing(encoder) => encoder
                .append(&message)
                .map(|_| ())
                .map_err(|error| format!("native RRD append failed: {error}")),
            RrdWriterState::Finished => Err("native RRD received data after finish".into()),
            RrdWriterState::Failed(error) => {
                let error = error.clone();
                Err(error)
            }
        };
        if let Err(error) = result {
            state.reject(error);
        }
    }

    fn flush_blocking(&self, _timeout: Duration) -> Result<(), SinkFlushError> {
        let mut state = match self.0.lock() {
            Ok(state) => state,
            Err(poisoned) => {
                eprintln!("native RRD writer lock was poisoned: {poisoned}");
                let mut state = poisoned.into_inner();
                state.reject("native RRD writer lock was poisoned".into());
                return Err(SinkFlushError::failed(
                    "native RRD writer lock was poisoned",
                ));
            }
        };
        if let Some(error) = state.state.failure() {
            return Err(SinkFlushError::failed(error.to_owned()));
        }
        if let RrdWriterState::Writing(encoder) = &mut state.state
            && let Err(error) = encoder.flush_blocking()
        {
            let error = format!("native RRD flush failed: {error}");
            state.reject(error.clone());
            return Err(SinkFlushError::failed(error));
        }
        Ok(())
    }

    fn defers_finalization_to_shutdown(&self) -> bool {
        true
    }
}

impl Drop for NativeRrdWriter {
    fn drop(&mut self) {
        if let RrdWriterState::Writing(encoder) =
            std::mem::replace(&mut self.state, RrdWriterState::Finished)
            && encoder.into_inner().is_err()
        {
            eprintln!("native RRD encoder could not be closed during drop");
        }
    }
}

fn validate_rrd_footer(file: &mut File) -> Result<(), String> {
    let validate = |file: &mut File| -> Result<(), Box<dyn std::error::Error>> {
        let bytes = file.metadata()?.len();
        let minimum = StreamHeader::ENCODED_SIZE_BYTES
            + MessageHeader::ENCODED_SIZE_BYTES
            + StreamFooter::ENCODED_SIZE_BYTES;
        if bytes < minimum as u64 || bytes > MAX_RRD_VALIDATION_BYTES {
            return Err("RRD length is outside the bounded validation range".into());
        }
        file.seek(SeekFrom::Start(0))?;
        let mut header = [0; StreamHeader::ENCODED_SIZE_BYTES];
        file.read_exact(&mut header)?;
        let header = StreamHeader::from_rrd_bytes(&header)?;
        if header.version != CrateVersion::LOCAL.to_bytes()
            || header.options != EncodingOptions::PROTOBUF_COMPRESSED
        {
            return Err("RRD header does not match the native encoder".into());
        }
        let footer_offset = bytes - StreamFooter::ENCODED_SIZE_BYTES as u64;
        file.seek(SeekFrom::Start(footer_offset))?;
        let mut footer = [0; StreamFooter::ENCODED_SIZE_BYTES];
        file.read_exact(&mut footer)?;
        let entry_count_offset = footer.len().saturating_sub(4);
        let entry_count = footer
            .get(entry_count_offset..)
            .ok_or("RRD footer entry count is out of range")?;
        if entry_count != 1_u32.to_le_bytes().as_slice() {
            return Err("RRD must contain exactly one footer entry".into());
        }
        let footer = StreamFooter::from_rrd_bytes(&footer)?;
        let entry = footer.entries.first().ok_or("RRD footer has no entry")?;
        let span = entry.rrd_footer_byte_span_from_start_excluding_header;
        if span.len > MAX_RRD_FOOTER_BYTES
            || span.start
                < (StreamHeader::ENCODED_SIZE_BYTES + MessageHeader::ENCODED_SIZE_BYTES) as u64
            || span.start.checked_add(span.len) != Some(footer_offset)
        {
            return Err("RRD footer span is invalid or exceeds the validation budget".into());
        }
        file.seek(SeekFrom::Start(
            span.start - MessageHeader::ENCODED_SIZE_BYTES as u64,
        ))?;
        let mut end = [0; MessageHeader::ENCODED_SIZE_BYTES];
        file.read_exact(&mut end)?;
        let end = MessageHeader::from_rrd_bytes(&end)?;
        if end.kind != MessageKind::End || end.len != span.len {
            return Err("RRD end frame does not match the footer span".into());
        }
        let mut payload = vec![0; usize::try_from(span.len)?];
        file.read_exact(&mut payload)?;
        if StreamFooter::compute_crc(&payload) != entry.crc_excluding_header {
            return Err("RRD footer CRC mismatch".into());
        }
        Ok(())
    };
    validate(file).map_err(|error| format!("native RRD validation failed: {error}"))
}

fn sync_rrd_directory(path: &Path) -> std::io::Result<()> {
    let parent = match path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        Some(parent) => parent,
        None => Path::new("."),
    };
    File::open(parent)?.sync_all()
}

fn finalize_rrd(path: &Path, marker: &Path, finish: Result<(), String>) -> Result<(), String> {
    finalize_rrd_with_sync(path, marker, finish, sync_rrd_directory)
}

fn finalize_rrd_with_sync(
    path: &Path,
    marker: &Path,
    finish: Result<(), String>,
    mut sync_directory: impl FnMut(&Path) -> std::io::Result<()>,
) -> Result<(), String> {
    let mut recovery = marker.as_os_str().to_os_string();
    recovery.push(".recovery");
    let recovery = PathBuf::from(recovery);
    let mut recovery_owned = false;
    let result = (|| {
        finish?;
        let mut file = File::open(path)
            .map_err(|error| format!("cannot open finished native RRD: {error}"))?;
        validate_rrd_footer(&mut file)?;
        file.sync_all()
            .map_err(|error| format!("cannot sync finished native RRD: {error}"))?;
        match fs::hard_link(marker, &recovery) {
            Ok(()) => recovery_owned = true,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let original = fs::symlink_metadata(marker).map_err(|error| error.to_string())?;
                let retained =
                    fs::symlink_metadata(&recovery).map_err(|error| error.to_string())?;
                if !original.is_file()
                    || !retained.is_file()
                    || original.dev() != retained.dev()
                    || original.ino() != retained.ino()
                {
                    return Err("native RRD recovery marker collision".into());
                }
                recovery_owned = true;
            }
            Err(error) => return Err(format!("cannot retain native RRD recovery marker: {error}")),
        }
        sync_directory(path)
            .map_err(|error| format!("cannot sync native RRD directory: {error}"))?;
        fs::remove_file(marker)
            .map_err(|error| format!("cannot remove native RRD incomplete marker: {error}"))?;
        sync_directory(path)
            .map_err(|error| format!("cannot sync native RRD marker removal: {error}"))?;
        fs::remove_file(&recovery)
            .map_err(|error| format!("cannot remove native RRD recovery marker: {error}"))?;
        Ok(())
    })();
    if let Err(mut error) = result {
        let retained_marker = if recovery_owned {
            if !marker.exists()
                && let Err(restore_error) = fs::hard_link(&recovery, marker)
            {
                error.push_str(&format!(
                    "; cannot restore incomplete marker: {restore_error}"
                ));
            }
            error.push_str(&format!(
                "; incomplete recovery marker {}",
                recovery.display()
            ));
            &recovery
        } else {
            marker
        };
        let retained = OpenOptions::new()
            .append(true)
            .open(retained_marker)
            .and_then(|mut file| {
                writeln!(file, "Native RRD finalization failed: {error}")?;
                file.sync_all()
            })
            .and_then(|()| sync_rrd_directory(retained_marker));
        return match retained {
            Ok(()) => Err(error),
            Err(retain_error) => Err(format!(
                "{error}; cannot persist incomplete marker {}: {retain_error}",
                retained_marker.display()
            )),
        };
    }
    Ok(())
}

#[cfg(test)]
mod blueprint_layout {
    use super::*;
    use rerun::external::re_sdk_types::{
        blueprint::{
            archetypes::{
                ContainerBlueprint, PanelBlueprint, TimePanelBlueprint, ViewBlueprint,
                ViewportBlueprint,
            },
            components::{
                ActiveTab, ContainerKind, IncludedContent, PanelState, PlayState, QueryExpression,
                RootContainer, TimelineName, ViewClass, ViewOrigin,
            },
        },
        components::Name,
    };
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct LayoutReadback {
        containers: BTreeMap<String, ContainerReadback>,
        views: BTreeMap<String, ViewReadback>,
        active_tabs: BTreeMap<String, Vec<String>>,
        panels: BTreeMap<String, PanelState>,
        timeline: Option<String>,
        play_state: Option<PlayState>,
        root: Option<String>,
    }

    #[derive(Default)]
    struct ContainerReadback {
        kind: Option<ContainerKind>,
        name: Option<String>,
        contents: Vec<String>,
    }

    #[derive(Default)]
    struct ViewReadback {
        class: Option<String>,
        name: Option<String>,
        origin: Option<String>,
        contents: Vec<String>,
    }

    fn read_layout(path: &Path) -> LayoutReadback {
        let decoder = re_log_encoding::Decoder::<LogMsg>::decode_eager(std::io::BufReader::new(
            File::open(path).expect("native rerun test operation"),
        ))
        .expect("native rerun test operation");
        read_messages(
            decoder
                .map(|message| message.expect("native rerun test operation"))
                .collect(),
        )
    }

    fn read_messages(messages: Vec<LogMsg>) -> LayoutReadback {
        macro_rules! wrapped_text {
            ($chunk:expr, $descriptor:expr, $component:ty) => {
                $chunk
                    .iter_component::<$component>($descriptor.component)
                    .flat_map(|row| {
                        row.iter()
                            .map(|value| value.0.to_string())
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>()
            };
        }
        let mut layout = LayoutReadback::default();
        for message in messages {
            let LogMsg::ArrowMsg(store, arrow) = message else {
                continue;
            };
            if store.kind() != re_log_types::StoreKind::Blueprint {
                continue;
            }
            let chunk =
                re_chunk::Chunk::from_arrow_msg(&arrow).expect("native rerun test operation");
            let entity = chunk.entity_path().to_string();
            if entity.starts_with("/container/") {
                let kind = chunk
                    .iter_component::<ContainerKind>(
                        ContainerBlueprint::descriptor_container_kind().component,
                    )
                    .next()
                    .and_then(|row| row.first().copied());
                let names =
                    wrapped_text!(chunk, ContainerBlueprint::descriptor_display_name(), Name);
                let contents = wrapped_text!(
                    chunk,
                    ContainerBlueprint::descriptor_contents(),
                    IncludedContent
                );
                let active = wrapped_text!(
                    chunk,
                    ContainerBlueprint::descriptor_active_tab(),
                    ActiveTab
                );
                let record = layout.containers.entry(entity.clone()).or_default();
                if kind.is_some() {
                    record.kind = kind;
                }
                if let Some(name) = names.first() {
                    record.name = Some(name.clone());
                }
                if !contents.is_empty() {
                    record.contents = contents;
                }
                if !active.is_empty() {
                    layout.active_tabs.insert(entity, active);
                }
            } else if entity.starts_with("/view/") {
                let view_contents = entity.strip_suffix("/ViewContents");
                let base = view_contents.unwrap_or(&entity).to_owned();
                let record = layout.views.entry(base.clone()).or_default();
                if view_contents.is_some() {
                    record.contents = wrapped_text!(
                        chunk,
                        rerun::external::re_sdk_types::blueprint::archetypes::ViewContents::descriptor_query(),
                        QueryExpression
                    );
                } else {
                    let class = wrapped_text!(
                        chunk,
                        ViewBlueprint::descriptor_class_identifier(),
                        ViewClass
                    );
                    let names =
                        wrapped_text!(chunk, ViewBlueprint::descriptor_display_name(), Name);
                    let origins =
                        wrapped_text!(chunk, ViewBlueprint::descriptor_space_origin(), ViewOrigin);
                    if let Some(class) = class.first() {
                        record.class = Some(class.clone());
                    }
                    if let Some(name) = names.first() {
                        record.name = Some(name.clone());
                    }
                    if let Some(origin) = origins.first() {
                        record.origin = Some(origin.clone());
                    }
                }
            } else if entity == "/viewport" {
                let roots = wrapped_text!(
                    chunk,
                    ViewportBlueprint::descriptor_root_container(),
                    RootContainer
                );
                if let Some(root) = roots.first() {
                    layout.root = Some(format!("/container/{root}"));
                }
            } else if matches!(
                entity.as_str(),
                "/blueprint_panel" | "/selection_panel" | "/time_panel"
            ) {
                let states = chunk
                    .iter_component::<PanelState>(PanelBlueprint::descriptor_state().component)
                    .chain(chunk.iter_component::<PanelState>(
                        TimePanelBlueprint::descriptor_state().component,
                    ))
                    .next()
                    .and_then(|row| row.first().copied());
                if let Some(state) = states {
                    layout.panels.insert(entity.clone(), state);
                }
                if entity == "/time_panel" {
                    layout.timeline = wrapped_text!(
                        chunk,
                        TimePanelBlueprint::descriptor_timeline(),
                        TimelineName
                    )
                    .first()
                    .cloned();
                    layout.play_state = chunk
                        .iter_component::<PlayState>(
                            TimePanelBlueprint::descriptor_play_state().component,
                        )
                        .next()
                        .and_then(|row| row.first().copied());
                }
            }
        }
        layout
    }

    fn blueprint_messages(live: bool) -> Vec<LogMsg> {
        let (recording, storage) = RecordingStreamBuilder::new("native_blueprint_test")
            .memory()
            .expect("native rerun test operation");
        make_blueprint(live, SignalConfig::DEFAULT)
            .send(&recording, rerun::blueprint::BlueprintActivation::default())
            .expect("native rerun test operation");
        storage.take()
    }

    fn tab_names(layout: &LayoutReadback) -> Vec<String> {
        child_names(
            layout,
            layout.root.as_deref().expect("viewport root container"),
        )
    }

    fn container<'a>(layout: &'a LayoutReadback, path: &str) -> &'a ContainerReadback {
        layout
            .containers
            .get(path)
            .unwrap_or_else(|| panic!("missing blueprint container {path}"))
    }

    fn view<'a>(layout: &'a LayoutReadback, path: &str) -> &'a ViewReadback {
        layout
            .views
            .get(path)
            .unwrap_or_else(|| panic!("missing blueprint view {path}"))
    }

    fn child_name(layout: &LayoutReadback, path: &str) -> String {
        layout
            .views
            .get(path)
            .and_then(|record| record.name.clone())
            .or_else(|| {
                layout
                    .containers
                    .get(path)
                    .and_then(|record| record.name.clone())
            })
            .unwrap_or_else(|| panic!("blueprint child {path} has no display name"))
    }

    fn child_names(layout: &LayoutReadback, path: &str) -> Vec<String> {
        container(layout, path)
            .contents
            .iter()
            .map(|child| child_name(layout, child))
            .collect()
    }

    fn collect_views(layout: &LayoutReadback, path: &str, views: &mut Vec<String>) {
        if layout.views.contains_key(path) {
            views.push(path.to_owned());
        } else if let Some(record) = layout.containers.get(path) {
            for child in &record.contents {
                collect_views(layout, child, views);
            }
        }
    }

    #[test]
    fn native_blueprint_opens_paused_on_overview_events_and_bounds_each_tab() {
        let directory = tempfile::tempdir().expect("native rerun test operation");
        let path = directory.path().join("native-blueprint-layout.rrd");
        let session =
            NativeRerun::start_recording(path.clone(), 8, 8).expect("native rerun test operation");
        let snapshot = session.shutdown();
        assert_eq!(snapshot.recording_state, RecordingState::Finalized);
        assert_eq!(snapshot.phase, Phase::Disabled);
        let layout = read_layout(&path);
        let root_path = layout.root.clone().expect("viewport root container");
        let root = container(&layout, &root_path);
        assert_eq!(root.kind, Some(ContainerKind::Tabs));
        assert!(root.name.is_none());
        assert!(
            layout.active_tabs.is_empty(),
            "no stored active tab override is needed because the first tab is the default"
        );
        assert_eq!(root.contents.len(), 7);
        assert_eq!(
            child_names(&layout, &root_path),
            [
                "Overview",
                "Signal",
                "Polarity",
                "Age",
                "Timing",
                "Contact",
                "Diagnostics"
            ]
        );
        assert_eq!(child_name(&layout, &root.contents[0]), "Overview");

        let overview = container(&layout, &root.contents[0]);
        assert_eq!(overview.kind, Some(ContainerKind::Horizontal));
        assert_eq!(overview.contents.len(), 2);
        let event_frame = view(&layout, &overview.contents[0]);
        assert_eq!(event_frame.class.as_deref(), Some("2D"));
        assert_eq!(
            event_frame.name.as_deref(),
            Some("ON / OFF event activity (last 10 ms)")
        );
        assert_eq!(event_frame.origin.as_deref(), Some("/events/activity"));
        assert_eq!(event_frame.contents.as_slice(), ["/events/activity"]);
        let orientation = container(&layout, &overview.contents[1]);
        assert_eq!(orientation.kind, Some(ContainerKind::Vertical));
        assert_eq!(
            child_names(&layout, &overview.contents[1]),
            ["Event rate (Hz)", "Trigger edges"]
        );
        let rates = view(&layout, &orientation.contents[0]);
        assert_eq!(rates.class.as_deref(), Some("TimeSeries"));
        assert_eq!(rates.origin.as_deref(), Some("/events/temporal/rates"));
        let triggers = view(&layout, &orientation.contents[1]);
        assert_eq!(triggers.class.as_deref(), Some("TimeSeries"));
        assert_eq!(triggers.origin.as_deref(), Some("/triggers/edges"));

        let signal = container(&layout, &root.contents[1]);
        assert_eq!(signal.kind, Some(ContainerKind::Vertical));
        assert_eq!(
            child_names(&layout, &root.contents[1]),
            [
                "Polarity field and dipole",
                "Dipole, balance and shape",
                "Coverage and gradient mean",
                "Signal definitions, coverage and limits"
            ]
        );

        let polarity = container(&layout, &root.contents[2]);
        assert_eq!(polarity.kind, Some(ContainerKind::Horizontal));
        assert_eq!(
            child_names(&layout, &root.contents[2]),
            ["ON events", "OFF events"]
        );
        for (path, origin) in polarity
            .contents
            .iter()
            .zip(["/events/activity_on", "/events/activity_off"])
        {
            let record = view(&layout, path);
            assert_eq!(record.class.as_deref(), Some("2D"));
            assert_eq!(record.origin.as_deref(), Some(origin));
        }

        let age = container(&layout, &root.contents[3]);
        assert_eq!(age.kind, Some(ContainerKind::Vertical));
        assert_eq!(age.contents.len(), 2);
        let age_image = view(&layout, &age.contents[0]);
        assert_eq!(age_image.class.as_deref(), Some("2D"));
        assert_eq!(
            age_image.name.as_deref(),
            Some("Last event age (last 10 ms)")
        );
        assert_eq!(age_image.origin.as_deref(), Some("/events/age"));
        assert_eq!(
            child_names(&layout, &age.contents[1]),
            ["ON event age (ms)", "OFF event age (ms)"]
        );

        let timing = container(&layout, &root.contents[4]);
        assert_eq!(timing.kind, Some(ContainerKind::Vertical));
        assert_eq!(
            child_names(&layout, &root.contents[4]),
            [
                "Event rate (Hz)",
                "Trigger edges",
                "Events around rising trigger (relative ms)"
            ]
        );
        let aligned = view(&layout, &timing.contents[2]);
        assert_eq!(aligned.class.as_deref(), Some("3D"));
        assert_eq!(aligned.origin.as_deref(), Some("/events/xy_time"));
        assert_eq!(
            view(&layout, &timing.contents[0]).class.as_deref(),
            Some("TimeSeries")
        );
        assert_eq!(
            view(&layout, &timing.contents[1]).origin.as_deref(),
            Some("/triggers/edges")
        );

        let contact = container(&layout, &root.contents[5]);
        assert_eq!(contact.kind, Some(ContainerKind::Vertical));
        assert_eq!(
            child_names(&layout, &root.contents[5]),
            ["Piezo pin voltage (mV, device clock)", "Piezo status"]
        );
        let piezo_voltage = view(&layout, &contact.contents[0]);
        assert_eq!(piezo_voltage.class.as_deref(), Some("TimeSeries"));
        assert_eq!(piezo_voltage.origin.as_deref(), Some("/piezo/voltage_mv"));

        let diagnostics = container(&layout, &root.contents[6]);
        assert_eq!(diagnostics.kind, Some(ContainerKind::Vertical));
        assert_eq!(
            child_names(&layout, &root.contents[6]),
            [
                "Session provenance",
                "Window coverage",
                "Trigger markers",
                "Trigger alignment status"
            ]
        );
        for path in &diagnostics.contents {
            assert_eq!(view(&layout, path).class.as_deref(), Some("TextLog"));
        }

        for (tab, path) in [
            "Overview",
            "Signal",
            "Polarity",
            "Age",
            "Timing",
            "Contact",
            "Diagnostics",
        ]
        .into_iter()
        .zip(&root.contents)
        {
            let mut views = Vec::new();
            collect_views(&layout, path, &mut views);
            assert!(!views.is_empty(), "{tab} has no views");
            let limit = if tab == "Signal" { 8 } else { 4 };
            assert!(views.len() <= limit, "{tab} has {} views", views.len());
            for view_path in views {
                let class = view(&layout, &view_path)
                    .class
                    .as_deref()
                    .unwrap_or_default();
                if tab == "Diagnostics" {
                    assert_eq!(class, "TextLog");
                } else if tab == "Contact" {
                    assert!(
                        matches!(class, "TimeSeries" | "TextLog"),
                        "unexpected Contact view class {class}"
                    );
                } else if tab == "Signal" {
                    assert!(
                        matches!(class, "2D" | "TimeSeries" | "TextLog"),
                        "unexpected Signal view class {class}"
                    );
                } else {
                    assert_ne!(class, "TextLog");
                }
                assert!(!(class == "3D") || tab == "Timing");
            }
        }

        for record in layout.views.values() {
            assert!(
                record
                    .name
                    .as_deref()
                    .is_some_and(|name| !name.trim().is_empty()),
                "every view needs a plain display name"
            );
            assert!(
                record
                    .origin
                    .as_deref()
                    .is_some_and(|origin| !origin.trim().is_empty()),
                "every view needs an entity origin"
            );
            assert!(!record.contents.is_empty());
        }

        assert_eq!(
            layout.panels.get("/blueprint_panel"),
            Some(&PanelState::Expanded)
        );
        assert_eq!(
            layout.panels.get("/selection_panel"),
            Some(&PanelState::Expanded)
        );
        assert_eq!(
            layout.panels.get("/time_panel"),
            Some(&PanelState::Expanded)
        );
        assert_eq!(layout.timeline.as_deref(), Some(TIMELINE));
        assert_eq!(
            layout.play_state,
            Some(PlayState::Paused),
            "an opened recording must pause at the first available frame instead of following the range end"
        );
    }

    #[test]
    fn file_and_live_blueprints_share_tabs_and_select_their_play_state() {
        assert_eq!(play_state(false), PlayState::Paused);
        assert_eq!(play_state(true), PlayState::Following);
        let file = read_messages(blueprint_messages(false));
        let live = read_messages(blueprint_messages(true));
        assert_eq!(file.play_state, Some(PlayState::Paused));
        assert_eq!(live.play_state, Some(PlayState::Following));
        assert_eq!(
            tab_names(&file),
            [
                "Overview",
                "Signal",
                "Polarity",
                "Age",
                "Timing",
                "Contact",
                "Diagnostics"
            ]
        );
        assert_eq!(tab_names(&file), tab_names(&live));
    }

    #[test]
    fn native_overview_activity_image_contains_lit_event_pixels() {
        let directory = tempfile::tempdir().expect("native rerun test operation");
        let path = directory.path().join("native-overview-pixels.rrd");
        let session =
            NativeRerun::start_recording(path.clone(), 8, 8).expect("native rerun test operation");
        session.submit(super::tests::fixture_batch());
        assert!(session.wait_for_samples(3, Duration::from_secs(10)));
        let snapshot = session.shutdown();
        assert_eq!(snapshot.recording_state, RecordingState::Finalized);
        let decoder = re_log_encoding::Decoder::<LogMsg>::decode_eager(std::io::BufReader::new(
            File::open(&path).expect("native rerun test operation"),
        ))
        .expect("native rerun test operation");
        let mut activity_pixels = 0;
        let mut age_pixels = 0;
        for message in decoder {
            let LogMsg::ArrowMsg(_, arrow) = message.expect("native rerun test operation") else {
                continue;
            };
            let chunk =
                re_chunk::Chunk::from_arrow_msg(&arrow).expect("native rerun test operation");
            let entity = chunk.entity_path().to_string();
            let lit = |buffer: &rerun::components::ImageBuffer| {
                buffer.0.iter().filter(|value| **value != 0).count()
            };
            let mut lit_pixels = 0;
            for row in chunk.iter_component::<rerun::components::ImageBuffer>(
                Image::descriptor_buffer().component,
            ) {
                for buffer in row.iter() {
                    lit_pixels = lit_pixels.max(lit(buffer));
                }
            }
            if entity == "/events/activity" {
                activity_pixels = activity_pixels.max(lit_pixels);
            } else if entity == "/events/age" {
                age_pixels = age_pixels.max(lit_pixels);
            }
        }
        assert!(
            activity_pixels > 0,
            "the default event frame must contain lit event pixels"
        );
        assert!(age_pixels > 0, "the age frame must contain lit pixels");
    }
}

#[cfg(test)]
#[path = "native_rerun_tests.rs"]
mod tests;
