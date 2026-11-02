use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    io::{BufRead, BufReader},
    path::PathBuf,
    pin::Pin,
    process::{Command, Stdio},
    sync::{
        Arc, Condvar, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
    },
    task::{Context as TaskContext, Poll, Waker},
    thread,
    time::{Duration, Instant},
};

use crate::capture_protocol::{
    self, Diagnostics, UiCommand,
    configuration::{self, ConfigurationState, Evk4DeviceCapabilities},
};
use crate::replay_analysis_ui::{
    ReplayAnalysisProgressEvent, ReplayAnalysisReady, ReplayAnalysisRequest, ReplayAnalysisResult,
    ReplayExportCancelRequest, ReplayOperation,
};
use crate::session_diagnostics::{MAX_SESSION_DIAGNOSTICS, SessionDiagnostic};

mod control_pipe;
use control_pipe::ControlPipe;

const STDERR_LIMIT: usize = 4096;
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Starting,
    Running,
    Stopping,
    Completed,
    Error,
}

#[derive(Clone, Debug)]
pub enum ReplayAnalysisEvent {
    Progress(ReplayAnalysisProgressEvent),
    Result(ReplayAnalysisResult),
}

#[derive(Clone, Debug)]
pub struct PreviewFrame {
    pub width: u32,
    pub height: u32,
    pub sequence: u64,
    pub sensor_clock_us: u64,
    pub pixels: Vec<u8>,
    pub image: Arc<gpui::RenderImage>,
    pub sensor_width: u32,
    pub sensor_height: u32,
}

impl PreviewFrame {
    fn make_image(pixels: &[u8], width: u32, height: u32) -> Arc<gpui::RenderImage> {
        let mut bgra = Vec::with_capacity(pixels.len() * 4);
        for pixel in pixels {
            bgra.extend_from_slice(match pixel {
                0 => &[0, 0, 0, 255],
                1 => &[0, 184, 255, 255],
                2 => &[255, 205, 0, 255],
                _ => &[0, 0, 0, 255],
            });
        }
        let buffer =
            image::RgbaImage::from_raw(width, height, bgra).expect("validated frame dimensions");
        Arc::new(gpui::RenderImage::new(vec![image::Frame::new(buffer)]))
    }
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub phase: Phase,
    pub message: String,
    pub elapsed: Duration,
    pub output_bytes: u64,
    pub event_rate: Option<f64>,
    pub frame: Option<Arc<PreviewFrame>>,
    pub total_events: u64,
    pub stderr: String,
    pub session_errors: Vec<SessionDiagnostic>,
    pub diagnostics: Option<Diagnostics>,
    pub source: Option<capture_protocol::Source>,
    pub camera_ready: bool,
    pub device_capabilities: Option<Evk4DeviceCapabilities>,
    pub configuration_state: Option<ConfigurationState>,
    pub acknowledged_configuration: Option<configuration::DeviceSensorConfiguration>,
    pub configuration_error: Option<String>,
    pub pending_configuration_request: Option<(u64, u64)>,
    pub pending_camera_reopen: bool,
    pub replay_analysis_ready: Option<ReplayAnalysisReady>,
}
impl Default for Snapshot {
    fn default() -> Self {
        Self {
            phase: Phase::Idle,
            message: "Idle".into(),
            elapsed: Duration::ZERO,
            output_bytes: 0,
            event_rate: None,
            frame: None,
            total_events: 0,
            stderr: String::new(),
            session_errors: Vec::new(),
            diagnostics: None,
            source: None,
            camera_ready: false,
            device_capabilities: None,
            configuration_state: None,
            acknowledged_configuration: None,
            configuration_error: None,
            pending_configuration_request: None,
            pending_camera_reopen: false,
            replay_analysis_ready: None,
        }
    }
}

#[derive(Clone)]
pub struct Supervisor {
    inner: Arc<Mutex<Snapshot>>,
    control: Arc<Mutex<Option<SyncSender<Control>>>>,
    notifications: Arc<NotificationRegistry>,
    event_latch: Arc<Mutex<Option<Arc<EventLatch>>>>,
    replay_analysis_events: Arc<Mutex<VecDeque<ReplayAnalysisEvent>>>,
    replay_request_state: Arc<Mutex<ReplayRequestState>>,
}

#[derive(Default)]
struct ReplayRequestState {
    generation: u64,
    last_request_id: u64,
    pending: Option<(u64, u64, bool)>,
}

#[derive(Default)]
struct SignalState {
    generation: u64,
    closed: bool,
    wakers: HashMap<u64, Waker>,
}

#[derive(Default)]
struct SnapshotSignal {
    state: Mutex<SignalState>,
    #[cfg(test)]
    changed: Condvar,
    next_waiter: AtomicU64,
}

impl SnapshotSignal {
    fn notify(&self) {
        let wakers = {
            let mut state = self.state.lock().expect("snapshot signal poisoned");
            if state.closed {
                return;
            }
            state.generation = state.generation.wrapping_add(1);
            std::mem::take(&mut state.wakers)
                .into_values()
                .collect::<Vec<_>>()
        };
        #[cfg(test)]
        self.changed.notify_all();
        for waker in wakers {
            waker.wake();
        }
    }

    #[cfg(test)]
    fn wait_timeout(&self, cursor: &AtomicU64, timeout: Duration) -> bool {
        let mut state = self.state.lock().expect("snapshot signal poisoned");
        let generation = cursor.load(Ordering::Relaxed);
        if state.generation == generation && !state.closed {
            let (next, _) = self
                .changed
                .wait_timeout_while(state, timeout, |state| {
                    state.generation == generation && !state.closed
                })
                .expect("snapshot signal poisoned");
            state = next;
        }
        if state.closed || state.generation == generation {
            return false;
        }
        cursor.store(state.generation, Ordering::Relaxed);
        true
    }

    fn cancel(&self) {
        let wakers = {
            let mut state = self.state.lock().expect("snapshot signal poisoned");
            state.closed = true;
            std::mem::take(&mut state.wakers)
                .into_values()
                .collect::<Vec<_>>()
        };
        #[cfg(test)]
        self.changed.notify_all();
        for waker in wakers {
            waker.wake();
        }
    }

    fn remove_waiter(&self, waiter: u64) {
        self.state
            .lock()
            .expect("snapshot signal poisoned")
            .wakers
            .remove(&waiter);
    }
}

#[derive(Default)]
pub(crate) struct NotificationRegistry {
    signals: Mutex<Vec<Weak<SnapshotSignal>>>,
}

impl NotificationRegistry {
    fn prune(&self) {
        self.signals
            .lock()
            .expect("snapshot subscribers poisoned")
            .retain(|signal| signal.strong_count() > 0);
    }

    fn remove(&self, signal: &Arc<SnapshotSignal>) {
        let signal_pointer = Arc::as_ptr(signal);
        self.signals
            .lock()
            .expect("snapshot subscribers poisoned")
            .retain(|candidate| {
                candidate.as_ptr() != signal_pointer && candidate.strong_count() > 0
            });
    }

    pub(crate) fn subscribe(self: &Arc<Self>) -> SnapshotSubscription {
        self.prune();
        let signal = Arc::new(SnapshotSignal::default());
        let cursor = Arc::new(AtomicU64::new(0));
        self.signals
            .lock()
            .expect("snapshot subscribers poisoned")
            .push(Arc::downgrade(&signal));
        signal.notify();
        SnapshotSubscription {
            signal,
            cursor,
            registry: Arc::downgrade(self),
        }
    }

    pub(crate) fn notify(&self) {
        let signals = {
            let mut signals = self.signals.lock().expect("snapshot subscribers poisoned");
            signals.retain(|signal| signal.strong_count() > 0);
            signals.iter().filter_map(Weak::upgrade).collect::<Vec<_>>()
        };
        for signal in signals {
            signal.notify();
        }
    }
}

pub struct SnapshotSubscription {
    signal: Arc<SnapshotSignal>,
    cursor: Arc<AtomicU64>,
    registry: Weak<NotificationRegistry>,
}

impl SnapshotSubscription {
    pub fn changed(&self) -> impl Future<Output = bool> + '_ {
        SnapshotChanged {
            subscription: self,
            observed: self.cursor.load(Ordering::Relaxed),
            waiter: self.signal.next_waiter.fetch_add(1, Ordering::Relaxed),
            complete: false,
        }
    }

    #[cfg(test)]
    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        self.signal.wait_timeout(&self.cursor, timeout)
    }
}

impl Clone for SnapshotSubscription {
    fn clone(&self) -> Self {
        let cursor = Arc::new(AtomicU64::new(self.cursor.load(Ordering::Relaxed)));
        Self {
            signal: Arc::clone(&self.signal),
            cursor,
            registry: self.registry.clone(),
        }
    }
}

impl Drop for SnapshotSubscription {
    fn drop(&mut self) {
        if Arc::strong_count(&self.signal) == 1 {
            self.signal.cancel();
            if let Some(registry) = self.registry.upgrade() {
                registry.remove(&self.signal);
            }
        }
    }
}

struct SnapshotChanged<'a> {
    subscription: &'a SnapshotSubscription,
    observed: u64,
    waiter: u64,
    complete: bool,
}

impl Future for SnapshotChanged<'_> {
    type Output = bool;

    fn poll(self: Pin<&mut Self>, context: &mut TaskContext<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let signal = &this.subscription.signal;
        let mut state = signal.state.lock().expect("snapshot signal poisoned");
        if state.closed {
            state.wakers.remove(&this.waiter);
            this.complete = true;
            return Poll::Ready(false);
        }
        let generation = state.generation;
        if generation != this.observed {
            this.observed = generation;
            this.subscription
                .cursor
                .store(generation, Ordering::Relaxed);
            state.wakers.remove(&this.waiter);
            this.complete = true;
            return Poll::Ready(true);
        }
        match state.wakers.get_mut(&this.waiter) {
            Some(waker) if waker.will_wake(context.waker()) => {}
            Some(waker) => *waker = context.waker().clone(),
            None => {
                state.wakers.insert(this.waiter, context.waker().clone());
            }
        }
        Poll::Pending
    }
}

impl Drop for SnapshotChanged<'_> {
    fn drop(&mut self) {
        if !self.complete {
            self.subscription.signal.remove_waiter(self.waiter);
        }
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default)]
struct EventStats {
    processed_reasons: u16,
    signaled_reasons: u16,
}

#[derive(Clone, Copy)]
enum WakeReason {
    StdoutState = 1,
    StdoutEof = 2,
    Stderr = 4,
    StderrEof = 8,
    Control = 16,
    ChildExit = 32,
    Shutdown = 64,
    StopWatchdog = 128,
}

#[derive(Default)]
struct WakeState {
    pending: u16,
    #[cfg(test)]
    processed_reasons: u16,
    #[cfg(test)]
    signaled_reasons: u16,
}

#[derive(Default)]
struct EventLatch {
    state: Mutex<WakeState>,
    changed: Condvar,
}

impl EventLatch {
    fn signal(&self, reason: WakeReason) {
        let mut state = self.state.lock().expect("worker wake latch poisoned");
        #[cfg(test)]
        {
            state.signaled_reasons |= reason as u16;
        }
        state.pending |= reason as u16;
        self.changed.notify_one();
    }

    fn wait(&self, timeout: Option<Duration>) -> Option<u16> {
        let mut state = self.state.lock().expect("worker wake latch poisoned");
        if state.pending == 0 {
            state = match timeout {
                Some(timeout) => {
                    let (state, result) = self
                        .changed
                        .wait_timeout_while(state, timeout, |state| state.pending == 0)
                        .expect("worker wake latch poisoned");
                    if result.timed_out() && state.pending == 0 {
                        return None;
                    }
                    state
                }
                None => self
                    .changed
                    .wait_while(state, |state| state.pending == 0)
                    .expect("worker wake latch poisoned"),
            };
        }
        let reasons = std::mem::take(&mut state.pending);
        #[cfg(test)]
        {
            state.processed_reasons |= reasons;
        }
        Some(reasons)
    }

    #[cfg(test)]
    fn stats(&self) -> (u16, u16) {
        let state = self.state.lock().expect("worker wake latch poisoned");
        (state.processed_reasons, state.signaled_reasons)
    }
}

impl WakeReason {
    fn present(self, reasons: u16) -> bool {
        reasons & self as u16 != 0
    }
}

pub(crate) enum Control {
    Stop,
    Command(UiCommand, String, u32),
    Configuration(Vec<u8>, u64, u64),
    ReplayAnalysis(Vec<u8>, u64, u64),
    ReplayExportCancel(Vec<u8>, u64, u64),
}

#[derive(Clone, Debug)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub output: PathBuf,
    pub telemetry: bool,
}

impl Supervisor {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Snapshot::default())),
            control: Arc::new(Mutex::new(None)),
            notifications: Arc::new(NotificationRegistry::default()),
            event_latch: Arc::new(Mutex::new(None)),
            replay_analysis_events: Arc::new(Mutex::new(VecDeque::new())),
            replay_request_state: Arc::new(Mutex::new(ReplayRequestState::default())),
        }
    }

    pub fn subscribe(&self) -> SnapshotSubscription {
        self.notifications.subscribe()
    }

    #[cfg(test)]
    fn event_stats(&self) -> EventStats {
        let (processed_reasons, signaled_reasons) = self
            .event_latch
            .lock()
            .expect("worker event latch poisoned")
            .as_ref()
            .map(|latch| latch.stats())
            .unwrap_or_default();
        EventStats {
            processed_reasons,
            signaled_reasons,
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        self.inner.lock().expect("snapshot mutex poisoned").clone()
    }

    #[cfg(test)]
    pub(crate) fn install_test_control_channel(&self, snapshot: Snapshot) -> Receiver<Control> {
        let (sender, receiver) = mpsc::sync_channel(8);
        *self.control.lock().expect("control mutex poisoned") = Some(sender);
        *self.inner.lock().expect("snapshot mutex poisoned") = snapshot;
        receiver
    }

    #[cfg(test)]
    pub(crate) fn accept_worker_configuration_state_for_test(
        &self,
        state: ConfigurationState,
    ) -> Result<(), String> {
        let mut snapshot = self.inner.lock().map_err(|_| "snapshot mutex poisoned")?;
        accept_configuration_state(&mut snapshot, state)?;
        drop(snapshot);
        self.notifications.notify();
        Ok(())
    }

    #[cfg(test)]
    pub fn start(&self, launch: Launch) -> Result<(), String> {
        self.start_source(launch, None)
    }

    pub fn start_source(
        &self,
        launch: Launch,
        source: Option<capture_protocol::Source>,
    ) -> Result<(), String> {
        let mut s = self.inner.lock().expect("snapshot mutex poisoned");
        if matches!(s.phase, Phase::Starting | Phase::Running | Phase::Stopping) {
            return Err("capture already active".into());
        }
        *s = Snapshot {
            phase: Phase::Starting,
            message: "Starting…".into(),
            source,
            ..Snapshot::default()
        };
        drop(s);
        self.replay_analysis_events
            .lock()
            .expect("replay analysis event queue poisoned")
            .clear();
        *self
            .replay_request_state
            .lock()
            .expect("replay request state poisoned") = ReplayRequestState::default();
        self.notifications.notify();
        let inner = Arc::clone(&self.inner);
        let (control, control_rx) = mpsc::sync_channel(8);
        *self.control.lock().expect("control mutex poisoned") = Some(control);
        let notifications = Arc::clone(&self.notifications);
        let replay_analysis_events = Arc::clone(&self.replay_analysis_events);
        let event_latch = Arc::new(EventLatch::default());
        *self
            .event_latch
            .lock()
            .expect("worker event latch poisoned") = Some(Arc::clone(&event_latch));
        let worker = thread::Builder::new()
            .name("capture-supervisor".into())
            .spawn(move || {
                run_worker(
                    launch,
                    inner,
                    control_rx,
                    notifications,
                    event_latch,
                    replay_analysis_events,
                )
            });
        match worker {
            Ok(_) => Ok(()),
            Err(e) => {
                let mut snapshot = self.inner.lock().expect("snapshot mutex poisoned");
                snapshot.phase = Phase::Error;
                snapshot.message = format!("Could not start supervisor: {e}");
                self.notifications.notify();
                if let Ok(mut guard) = self.control.lock() {
                    *guard = None;
                }
                Err(e.to_string())
            }
        }
    }

    pub fn submit_configuration_state(&self, state: ConfigurationState) -> Result<(), String> {
        self.submit_configuration_state_with_reopen(state, false)
    }

    pub fn submit_camera_reopen_state(&self, state: ConfigurationState) -> Result<(), String> {
        self.submit_configuration_state_with_reopen(state, true)
    }

    fn submit_configuration_state_with_reopen(
        &self,
        mut state: ConfigurationState,
        reopen: bool,
    ) -> Result<(), String> {
        let snapshot = self.snapshot();
        if snapshot.pending_configuration_request.is_some() {
            return Err("a camera configuration request is already pending".into());
        }
        let current = snapshot
            .configuration_state
            .as_ref()
            .ok_or_else(|| "physical camera controls require a ready, active camera".to_owned())?;
        if state.session_generation != current.session_generation {
            return Err("configuration session generation is stale".into());
        }
        if state.transport != current.transport {
            return Err("host transport changes require reopening the capture".into());
        }
        let previous_request_failed = current.request_id > current.acknowledged_request_id
            && matches!(
                current.apply_status,
                capture_protocol::wire::ApplyStatus::Rejected
                    | capture_protocol::wire::ApplyStatus::Failed
            );
        let retrying_previous_request = previous_request_failed
            && state.requested == current.requested
            && state.visualization == current.visualization;
        let retry_baseline = if previous_request_failed
            && (state.requested != current.requested || retrying_previous_request)
        {
            Some(
                snapshot
                    .acknowledged_configuration
                    .as_ref()
                    .ok_or_else(|| {
                        "the last acknowledged camera configuration is unavailable for retry"
                            .to_owned()
                    })?,
            )
        } else {
            None
        };
        let change_baseline = retry_baseline.unwrap_or(&current.requested);
        let sensor_changed = state.requested != *change_baseline;
        if snapshot.source != Some(capture_protocol::Source::Camera) && sensor_changed {
            return Err("physical camera controls require a ready, active camera; sensor configuration is unavailable for replay and synthetic sources".into());
        }
        if snapshot.source == Some(capture_protocol::Source::Camera)
            && (!snapshot.camera_ready || snapshot.phase != Phase::Running)
        {
            return Err("physical camera controls require a ready, active camera".into());
        }
        if sensor_changed && recording_locked(&snapshot) {
            return Err("trial-sensitive camera controls are locked during recording".into());
        }
        state.recording = current.recording.clone();
        if sensor_changed {
            if reopen {
                let changed = configuration::validate_reopen_sensor_configuration(
                    change_baseline,
                    &state.requested,
                    snapshot
                        .device_capabilities
                        .as_ref()
                        .ok_or_else(|| "camera capabilities are not available".to_owned())?,
                )
                .map_err(|error| format!("invalid camera reopen configuration: {error:?}"))?;
                if !changed {
                    return Err("camera reopen request must change an open-time field".into());
                }
            } else {
                validate_live_sensor_changes(
                    change_baseline,
                    &state.requested,
                    snapshot.device_capabilities.as_ref(),
                )?;
            }
        } else if reopen {
            return Err("camera reopen request must change an open-time field".into());
        }
        state.request_id = current.request_id.saturating_add(1).max(1);
        state.acknowledged_request_id = current.acknowledged_request_id;
        state.current = current.current.clone();
        state.current_origin = current.current_origin;
        state.applied = current.applied.clone();
        state.applied_origin = current.applied_origin;
        state.readback_mode = current.readback_mode;
        state.apply_status = capture_protocol::wire::ApplyStatus::Pending;
        state.error = None;
        configuration::validate_configuration_state(
            &state,
            Some(current.session_generation),
            Some(current.request_id),
            None,
        )
        .map_err(|error| format!("invalid camera configuration: {error:?}"))?;
        let mut outbound = state.clone();
        outbound.acknowledged_request_id = 0;
        let bytes = configuration::encode_configuration_state(&outbound)
            .map_err(|error| format!("could not encode camera configuration: {error:?}"))?;
        let request = (state.session_generation, state.request_id);
        let sender = self
            .control
            .lock()
            .map_err(|_| "capture control is busy".to_owned())?
            .clone()
            .ok_or_else(|| "capture is not active".to_owned())?;
        let mut active = self
            .inner
            .lock()
            .map_err(|_| "capture state is unavailable".to_owned())?;
        if active.pending_configuration_request.is_some()
            || active.configuration_state.as_ref() != Some(current)
            || active.source != snapshot.source
        {
            return Err("configuration changed before the request could be admitted".into());
        }
        if active.phase != Phase::Running
            || active.source.is_none()
            || (active.source == Some(capture_protocol::Source::Camera) && !active.camera_ready)
        {
            return Err("configuration requires a ready, active capture source".into());
        }
        if sensor_changed && recording_locked(&active) {
            return Err("trial-sensitive camera controls are locked during recording".into());
        }
        let previous_error = active.configuration_error.take();
        active.pending_configuration_request = Some(request);
        active.pending_camera_reopen = reopen;
        active.configuration_state = Some(state);
        if let Err(error) = sender.try_send(Control::Configuration(bytes, request.0, request.1)) {
            active.pending_configuration_request = None;
            active.pending_camera_reopen = false;
            active.configuration_state = Some(current.clone());
            active.configuration_error = previous_error;
            return Err(match error {
                mpsc::TrySendError::Full(_) => "camera configuration queue is full".into(),
                mpsc::TrySendError::Disconnected(_) => "capture control is disconnected".into(),
            });
        }
        drop(active);
        self.notifications.notify();
        self.signal_worker(WakeReason::Control);
        Ok(())
    }

    pub fn stop(&self) {
        let mut shutdown = true;
        if let Ok(guard) = self.control.lock() {
            if let Some(tx) = guard.as_ref() {
                match tx.try_send(Control::Stop) {
                    Ok(()) => {
                        shutdown = false;
                        self.signal_worker(WakeReason::Control);
                    }
                    Err(mpsc::TrySendError::Full(_)) => {}
                    Err(mpsc::TrySendError::Disconnected(_)) => {}
                }
            }
        }
        if shutdown {
            self.signal_worker(WakeReason::Shutdown);
        }
    }

    pub fn command(
        &self,
        kind: UiCommand,
        path: String,
        accumulation_ms: u32,
    ) -> Result<(), String> {
        if path.len() > 4096 {
            return Err("capture command path exceeds 4096 bytes".into());
        }
        let guard = self
            .control
            .lock()
            .map_err(|_| "capture control is busy".to_owned())?;
        let sender = guard
            .as_ref()
            .ok_or_else(|| "capture is not active".to_owned())?;
        sender
            .try_send(Control::Command(kind, path, accumulation_ms))
            .map_err(|_| "capture command queue is full".to_owned())?;
        self.signal_worker(WakeReason::Control);
        Ok(())
    }

    pub fn submit_replay_analysis_request(
        &self,
        request: ReplayAnalysisRequest,
    ) -> Result<(), String> {
        let snapshot = self.snapshot();
        if snapshot.source != Some(capture_protocol::Source::Replay)
            || snapshot.phase != Phase::Running
        {
            return Err("replay analysis requires an active replay source".into());
        }
        let ready = snapshot
            .replay_analysis_ready
            .as_ref()
            .ok_or_else(|| "replay analysis has no validated backend snapshot".to_owned())?;
        if ready.generation != request.generation
            || ready.snapshot.timeline.source_path != request.input_path
        {
            return Err("replay analysis request source or generation is stale".into());
        }
        let is_export = matches!(&request.operation, ReplayOperation::ExportClip { .. });
        let bytes = crate::replay_analysis_wire::encode_request(&request)?;
        let mut request_state = self
            .replay_request_state
            .lock()
            .map_err(|_| "replay request state is busy".to_owned())?;
        if request_state.generation != request.generation.0 {
            *request_state = ReplayRequestState {
                generation: request.generation.0,
                ..ReplayRequestState::default()
            };
        }
        if request_state.pending.is_some() {
            return Err("a replay-analysis request is already awaiting acknowledgement".into());
        }
        if request.request_id.0 == 0 || request.request_id.0 <= request_state.last_request_id {
            return Err("replay-analysis request ID is stale or non-monotonic".into());
        }
        let sender = self
            .control
            .lock()
            .map_err(|_| "capture control is busy".to_owned())?
            .clone()
            .ok_or_else(|| "capture is not active".to_owned())?;
        sender
            .try_send(Control::ReplayAnalysis(
                bytes,
                request.generation.0,
                request.request_id.0,
            ))
            .map_err(|_| "replay-analysis control queue is full".to_owned())?;
        request_state.last_request_id = request.request_id.0;
        request_state.pending = Some((request.generation.0, request.request_id.0, is_export));
        self.signal_worker(WakeReason::Control);
        Ok(())
    }

    pub fn cancel_replay_export(&self, request: ReplayExportCancelRequest) -> Result<(), String> {
        let snapshot = self.snapshot();
        if snapshot.source != Some(capture_protocol::Source::Replay)
            || snapshot.phase != Phase::Running
        {
            return Err("clip export cancellation requires an active replay source".into());
        }
        let request_state = self
            .replay_request_state
            .lock()
            .map_err(|_| "replay request state is busy".to_owned())?;
        if request_state.pending != Some((request.generation.0, request.export_request_id.0, true))
        {
            return Err("clip export cancellation request is stale".into());
        }
        let bytes = crate::replay_analysis_wire::encode_cancel(&request)?;
        let sender = self
            .control
            .lock()
            .map_err(|_| "capture control is busy".to_owned())?
            .clone()
            .ok_or_else(|| "capture is not active".to_owned())?;
        sender
            .try_send(Control::ReplayExportCancel(
                bytes,
                request.generation.0,
                request.export_request_id.0,
            ))
            .map_err(|_| "replay export cancellation queue is full".to_owned())?;
        self.signal_worker(WakeReason::Control);
        Ok(())
    }

    pub fn take_replay_analysis_events(&self) -> Vec<ReplayAnalysisEvent> {
        let events = {
            let mut queue = self
                .replay_analysis_events
                .lock()
                .expect("replay analysis event queue poisoned");
            queue.drain(..).collect::<Vec<_>>()
        };
        if let Ok(mut state) = self.replay_request_state.lock() {
            for event in &events {
                if let ReplayAnalysisEvent::Result(result) = event
                    && state.pending.is_some_and(|pending| {
                        pending.0 == result.generation.0 && pending.1 == result.request_id.0
                    })
                {
                    state.pending = None;
                }
            }
        }
        events
    }

    fn signal_worker(&self, reason: WakeReason) {
        if let Ok(latch) = self.event_latch.lock()
            && let Some(latch) = latch.as_ref()
        {
            latch.signal(reason);
        }
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        if Arc::strong_count(&self.control) != 1
            || !self.inner.lock().is_ok_and(|snapshot| {
                matches!(
                    snapshot.phase,
                    Phase::Starting | Phase::Running | Phase::Stopping
                )
            })
        {
            return;
        }
        self.signal_worker(WakeReason::Shutdown);
        if let Ok(guard) = self.control.lock()
            && let Some(sender) = guard.as_ref()
        {
            let _ = sender.try_send(Control::Stop);
        }
    }
}

fn recording_locked(snapshot: &Snapshot) -> bool {
    let Some(phase) = snapshot
        .diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.recording.phase)
    else {
        return true;
    };
    matches!(
        phase,
        capture_protocol::wire::RecordingPhase::Starting
            | capture_protocol::wire::RecordingPhase::Recording
            | capture_protocol::wire::RecordingPhase::Flushing
            | capture_protocol::wire::RecordingPhase::Failed
    )
}

fn validate_live_sensor_changes(
    before: &configuration::DeviceSensorConfiguration,
    after: &configuration::DeviceSensorConfiguration,
    capabilities: Option<&Evk4DeviceCapabilities>,
) -> Result<(), String> {
    use capture_protocol::wire::{AttributeId as Id, ChangeMode, ConstraintKnowledge};

    let changes = [
        (Id::BiasPr, before.biases.pr != after.biases.pr),
        (Id::BiasFo, before.biases.fo != after.biases.fo),
        (Id::BiasHpf, before.biases.hpf != after.biases.hpf),
        (
            Id::BiasDiffOn,
            before.biases.diff_on != after.biases.diff_on,
        ),
        (Id::BiasDiff, before.biases.diff != after.biases.diff),
        (
            Id::BiasDiffOff,
            before.biases.diff_off != after.biases.diff_off,
        ),
        (Id::BiasInv, before.biases.inv != after.biases.inv),
        (Id::BiasRefr, before.biases.refr != after.biases.refr),
        (Id::BiasReqpuy, before.biases.reqpuy != after.biases.reqpuy),
        (Id::BiasReqpux, before.biases.reqpux != after.biases.reqpux),
        (
            Id::BiasSendreqpdy,
            before.biases.sendreqpdy != after.biases.sendreqpdy,
        ),
        (
            Id::BiasUnknown1,
            before.biases.unknown_1 != after.biases.unknown_1,
        ),
        (
            Id::BiasUnknown2,
            before.biases.unknown_2 != after.biases.unknown_2,
        ),
        (Id::XMask, before.x_mask != after.x_mask),
        (Id::YMask, before.y_mask != after.y_mask),
        (Id::PixelMask, before.pixel_mask != after.pixel_mask),
        (
            Id::MaskIntersectionOnly,
            before.mask_intersection_only != after.mask_intersection_only,
        ),
        (
            Id::EnableExternalTrigger,
            before.enable_external_trigger != after.enable_external_trigger,
        ),
        (
            Id::EnableOutput,
            before.enable_output != after.enable_output,
        ),
        (Id::Clock, before.clock != after.clock),
        (Id::RateLimiter, before.rate_limiter != after.rate_limiter),
    ];
    let capabilities =
        capabilities.ok_or_else(|| "camera capabilities are not available".to_owned())?;
    for (id, changed) in changes {
        if !changed {
            continue;
        }
        let descriptor = capabilities
            .attributes
            .iter()
            .find(|item| item.id == id)
            .ok_or_else(|| format!("camera does not describe writable attribute {id:?}"))?;
        if !descriptor.writable || descriptor.change_mode != ChangeMode::LiveUpdate {
            return Err(format!(
                "camera attribute {id:?} is not writable as a live update"
            ));
        }
        let is_bias = matches!(
            id,
            Id::BiasPr
                | Id::BiasFo
                | Id::BiasHpf
                | Id::BiasDiffOn
                | Id::BiasDiff
                | Id::BiasDiffOff
                | Id::BiasInv
                | Id::BiasRefr
                | Id::BiasReqpuy
                | Id::BiasReqpux
                | Id::BiasSendreqpdy
                | Id::BiasUnknown1
                | Id::BiasUnknown2
        );
        if is_bias {
            let bounds = &descriptor.bounds;
            let native_threshold_representation = capabilities.model
                == capture_protocol::wire::DeviceModel::PropheseeEvk4
                && capabilities.driver_name == "neuromorphic_drivers"
                && capabilities.driver_version == "0.17.0"
                && matches!(id, Id::BiasDiffOn | Id::BiasDiffOff);
            if native_threshold_representation {
                if bounds.knowledge != ConstraintKnowledge::Known
                    || bounds.provenance != capture_protocol::wire::ConstraintProvenance::WireType
                    || bounds.minimum != Some(configuration::CapabilityValue::Int16(0))
                    || bounds.maximum
                        != Some(configuration::CapabilityValue::Int16(i16::from(u8::MAX)))
                    || bounds.tuple_length != 0
                    || bounds.minimum_provenance
                        != capture_protocol::wire::ConstraintProvenance::WireType
                    || bounds.maximum_provenance
                        != capture_protocol::wire::ConstraintProvenance::WireType
                {
                    return Err(format!(
                        "native threshold representation bounds are invalid for {id:?}"
                    ));
                }
            } else if bounds.knowledge != ConstraintKnowledge::Known
                || bounds.provenance != capture_protocol::wire::ConstraintProvenance::DeviceReadback
                || bounds.minimum_provenance
                    != capture_protocol::wire::ConstraintProvenance::DeviceReadback
                || bounds.maximum_provenance
                    != capture_protocol::wire::ConstraintProvenance::DeviceReadback
            {
                return Err(format!(
                    "device-reported safe bounds are unavailable for {id:?}"
                ));
            }
        }
    }
    let mut bias_bounds = std::collections::BTreeMap::new();
    for (name, id) in [
        ("pr", Id::BiasPr),
        ("fo", Id::BiasFo),
        ("hpf", Id::BiasHpf),
        ("diff_on", Id::BiasDiffOn),
        ("diff", Id::BiasDiff),
        ("diff_off", Id::BiasDiffOff),
        ("inv", Id::BiasInv),
        ("refr", Id::BiasRefr),
        ("reqpuy", Id::BiasReqpuy),
        ("reqpux", Id::BiasReqpux),
        ("sendreqpdy", Id::BiasSendreqpdy),
        ("unknown_1", Id::BiasUnknown1),
        ("unknown_2", Id::BiasUnknown2),
    ] {
        if let Some(descriptor) = capabilities.attributes.iter().find(|item| item.id == id) {
            if let (
                Some(configuration::CapabilityValue::Int16(minimum)),
                Some(configuration::CapabilityValue::Int16(maximum)),
            ) = (&descriptor.bounds.minimum, &descriptor.bounds.maximum)
            {
                bias_bounds.insert(name, (*minimum, *maximum));
            }
        }
    }
    configuration::validate_sensor_configuration(after, Some(&bias_bounds))
        .map_err(|error| format!("camera configuration validation failed: {error:?}"))
}

fn accept_configuration_state(
    snapshot: &mut Snapshot,
    state: ConfigurationState,
) -> Result<(), String> {
    let pending = snapshot.pending_configuration_request;
    let previous = snapshot.configuration_state.as_ref();
    let reopen_generation = snapshot.pending_camera_reopen
        && pending.is_some_and(|(generation, request_id)| {
            previous.is_some_and(|old| {
                old.session_generation == generation && old.request_id == request_id
            }) && state.session_generation > generation
                && state.request_id == 1
                && state.acknowledged_request_id == 1
                && state.apply_status == capture_protocol::wire::ApplyStatus::AppliedUnverified
                && state.current.as_ref() == Some(&state.requested)
                && state.applied.as_ref() == Some(&state.requested)
                && state.recording.phase == capture_protocol::wire::RecordingPhase::Idle
                && previous.is_some_and(|old| old.requested == state.requested)
        });
    if snapshot.configuration_state.as_ref().is_some_and(|old| {
        (old.session_generation != state.session_generation && !reopen_generation)
            || (state.request_id < old.request_id && !reopen_generation)
            || (state.session_generation == old.session_generation
                && state.acknowledged_request_id < old.acknowledged_request_id)
    }) {
        return Err("stale configuration state ignored".into());
    }
    let generation_changed =
        previous.is_some_and(|old| old.session_generation != state.session_generation);
    let matching_pending =
        pending == Some((state.session_generation, state.request_id)) || reopen_generation;
    if let Some((generation, request_id)) = pending {
        if (generation != state.session_generation || request_id != state.request_id)
            && !reopen_generation
        {
            return Err("stale configuration acknowledgement ignored".into());
        }
        let previous_acknowledgement = previous
            .filter(|old| old.session_generation == state.session_generation)
            .map_or(0, |old| old.acknowledged_request_id);
        let matching_request_id = if reopen_generation {
            state.request_id
        } else {
            request_id
        };
        match state.apply_status {
            capture_protocol::wire::ApplyStatus::DriverCallReturned => {
                if state.acknowledged_request_id != previous_acknowledgement
                    || previous.is_some_and(|old| {
                        state.current != old.current
                            || state.current_origin != old.current_origin
                            || state.applied != old.applied
                            || state.applied_origin != old.applied_origin
                    })
                {
                    return Err("DriverCallReturned changed an acknowledged camera shadow".into());
                }
            }
            capture_protocol::wire::ApplyStatus::Rejected
            | capture_protocol::wire::ApplyStatus::Failed => {
                if state.acknowledged_request_id != previous_acknowledgement {
                    return Err("failed configuration changed the acknowledged request ID".into());
                }
                if previous.is_some_and(|old| {
                    state.current != old.current
                        || state.current_origin != old.current_origin
                        || state.applied != old.applied
                        || state.applied_origin != old.applied_origin
                }) {
                    return Err("failed configuration changed an acknowledged camera shadow".into());
                }
            }
            _ => {
                if state.acknowledged_request_id != 0
                    && state.acknowledged_request_id != matching_request_id
                    && state.acknowledged_request_id != previous_acknowledgement
                {
                    return Err("configuration acknowledgement request ID is stale".into());
                }
            }
        }
    }
    let applied_acknowledgement = state.request_id == state.acknowledged_request_id
        && matches!(
            state.apply_status,
            capture_protocol::wire::ApplyStatus::AppliedUnverified
                | capture_protocol::wire::ApplyStatus::VerifiedReadback
        );
    if applied_acknowledgement {
        snapshot.acknowledged_configuration = state.applied.clone();
    }
    let terminal_request = matching_pending
        && matches!(
            state.apply_status,
            capture_protocol::wire::ApplyStatus::DriverCallReturned
                | capture_protocol::wire::ApplyStatus::Rejected
                | capture_protocol::wire::ApplyStatus::Failed
        )
        || matching_pending && applied_acknowledgement;
    if terminal_request {
        snapshot.pending_configuration_request = None;
        snapshot.pending_camera_reopen = false;
    }
    if generation_changed {
        snapshot.session_errors.clear();
        snapshot.stderr.clear();
    }
    snapshot.configuration_error = state.error.clone();
    snapshot.configuration_state = Some(state);
    Ok(())
}

fn fail_pending_configuration(snapshot: &mut Snapshot, request: (u64, u64), error: &str) -> bool {
    if snapshot.pending_configuration_request != Some(request) {
        return false;
    }
    if let Some(state) = snapshot.configuration_state.as_mut()
        && (state.session_generation, state.request_id) == request
    {
        state.apply_status = capture_protocol::wire::ApplyStatus::Failed;
        state.error = Some(error.to_owned());
    }
    snapshot.pending_configuration_request = None;
    snapshot.pending_camera_reopen = false;
    snapshot.configuration_error = Some(error.to_owned());
    true
}

fn set(
    inner: &Arc<Mutex<Snapshot>>,
    notifications: &Arc<NotificationRegistry>,
    f: impl FnOnce(&mut Snapshot),
) {
    if let Ok(mut s) = inner.lock() {
        f(&mut s);
        drop(s);
        notifications.notify();
    }
}

#[derive(Default)]
struct ReaderState {
    frame: Option<PreviewFrame>,
    total_events: u64,
    session_errors: VecDeque<SessionDiagnostic>,
    error: Option<String>,
    diagnostics: Option<Diagnostics>,
    device_capabilities: Option<Evk4DeviceCapabilities>,
    configuration_state: Option<ConfigurationState>,
    replay_analysis_ready: Option<ReplayAnalysisReady>,
    camera_ready: bool,
    stdout_eof: bool,
    stderr: String,
    stderr_eof: bool,
}

impl ReaderState {
    fn push_session_error(&mut self, category: &str, message: &str) {
        let diagnostic = SessionDiagnostic::from_worker(category, message);
        if self.session_errors.iter().any(|existing| {
            existing.category == diagnostic.category && existing.detail == diagnostic.detail
        }) {
            return;
        }
        if self.session_errors.len() == MAX_SESSION_DIAGNOSTICS {
            self.session_errors.pop_front();
        }
        self.session_errors.push_back(diagnostic);
    }

    fn push_stderr(&mut self, message: &str) {
        for character in message.chars().chain(std::iter::once('\n')) {
            if self.stderr.len() + character.len_utf8() > STDERR_LIMIT {
                break;
            }
            self.stderr.push(character);
        }
    }
}

fn queue_replay_analysis_event(
    queue: &Arc<Mutex<VecDeque<ReplayAnalysisEvent>>>,
    event: ReplayAnalysisEvent,
) {
    let mut queue = queue.lock().expect("replay analysis event queue poisoned");
    match &event {
        ReplayAnalysisEvent::Progress(progress) => {
            if let Some(index) = queue.iter().position(|existing| {
                matches!(existing, ReplayAnalysisEvent::Progress(previous)
                    if previous.generation == progress.generation
                        && previous.request_id == progress.request_id)
            }) {
                queue.remove(index);
            }
        }
        ReplayAnalysisEvent::Result(result) => {
            if let Some(index) = queue.iter().position(|existing| {
                matches!(existing, ReplayAnalysisEvent::Result(previous)
                    if previous.generation == result.generation
                        && previous.request_id == result.request_id)
            }) {
                queue.remove(index);
            }
        }
    }
    if queue.len() >= 64 {
        if let Some(index) = queue
            .iter()
            .position(|existing| matches!(existing, ReplayAnalysisEvent::Progress(_)))
        {
            queue.remove(index);
        } else {
            queue.pop_front();
        }
    }
    queue.push_back(event);
}

fn append_limited(target: &mut String, value: &str) {
    for character in value.chars() {
        if target.len() + character.len_utf8() > STDERR_LIMIT {
            break;
        }
        target.push(character);
    }
}

fn send_shutdown_command(
    child_stdin: &mut ControlPipe<std::process::ChildStdin>,
    stderr_text: &mut String,
) -> bool {
    let bytes = capture_protocol::encode_command(UiCommand::Shutdown, "", 0);
    if let Err(error) = child_stdin.send(&bytes) {
        append_limited(
            stderr_text,
            &format!("graceful shutdown command delivery failed: {error}\\n"),
        );
        return false;
    }
    true
}

fn request_stop(
    child_pid: &str,
    shutdown_input: Option<&mut ControlPipe<std::process::ChildStdin>>,
    inner: &Arc<Mutex<Snapshot>>,
    notifications: &Arc<NotificationRegistry>,
    latch: &Arc<EventLatch>,
    watchdog_cancel: &mut Option<mpsc::Receiver<()>>,
    stop_watchdog: &mut Option<thread::JoinHandle<()>>,
    stopping: &mut bool,
    stderr_text: &mut String,
    message: &str,
) {
    if *stopping {
        return;
    }
    *stopping = true;
    set(inner, notifications, |snapshot| {
        snapshot.phase = Phase::Stopping;
        snapshot.message = message.to_owned();
    });
    if let Some(cancelled) = watchdog_cancel.take() {
        let watchdog_latch = Arc::clone(latch);
        *stop_watchdog = Some(thread::spawn(move || {
            if matches!(
                cancelled.recv_timeout(STOP_TIMEOUT),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                watchdog_latch.signal(WakeReason::StopWatchdog);
            }
        }));
    }
    if !shutdown_input.is_some_and(|input| send_shutdown_command(input, stderr_text)) {
        let process_group = format!("-{child_pid}");
        if let Err(error) = Command::new("/bin/kill")
            .args(["-s", "INT", &process_group])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            stderr_text.push_str(&format!("interrupt signal failed: {error}\n"));
        }
    }
}

fn run_worker(
    launch: Launch,
    inner: Arc<Mutex<Snapshot>>,
    control: Receiver<Control>,
    notifications: Arc<NotificationRegistry>,
    latch: Arc<EventLatch>,
    replay_analysis_events: Arc<Mutex<VecDeque<ReplayAnalysisEvent>>>,
) {
    use std::os::unix::process::CommandExt;

    let native_shutdown = launch
        .program
        .file_name()
        .is_some_and(|name| name == "capture_native");
    let mut command = Command::new(&launch.program);
    command
        .args(&launch.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            set(&inner, &notifications, |snapshot| {
                snapshot.phase = Phase::Error;
                snapshot.message = format!("Could not start {}: {error}", launch.program.display());
                snapshot
                    .session_errors
                    .push(SessionDiagnostic::from_terminal(
                        snapshot.source,
                        &snapshot.message,
                    ));
            });
            return;
        }
    };
    let process_id = child.id();
    let process_id_text = process_id.to_string();
    let mut child_stdin = match ControlPipe::new(child.stdin.take().expect("piped child stdin")) {
        Ok(input) => input,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            set(&inner, &notifications, |snapshot| {
                snapshot.phase = Phase::Error;
                snapshot.message = format!("Could not configure capture control pipe: {error}");
            });
            return;
        }
    };
    let stdout = child.stdout.take().expect("piped child stdout");
    let stderr = child.stderr.take().expect("piped child stderr");
    let output_state = Arc::new(Mutex::new(ReaderState::default()));
    let stdout_state = Arc::clone(&output_state);
    let stdout_latch = Arc::clone(&latch);
    let stdout_replay_analysis_events = Arc::clone(&replay_analysis_events);
    let stdout_thread = thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut sequence = 0;
        loop {
            match capture_protocol::read_message(&mut reader, &mut sequence) {
                Ok(Some(Ok(capture_protocol::Message::Frame(frame)))) => {
                    if let Ok(mut state) = stdout_state.lock() {
                        state.frame = Some(PreviewFrame {
                            width: frame.width,
                            height: frame.height,
                            sequence: frame.sequence,
                            sensor_clock_us: frame.sensor_clock_us,
                            image: PreviewFrame::make_image(
                                &frame.pixels,
                                frame.width,
                                frame.height,
                            ),
                            pixels: frame.pixels,
                            sensor_width: frame.sensor_width,
                            sensor_height: frame.sensor_height,
                        });
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::Ready {
                    source: ready_source,
                    device,
                    ..
                }))) => {
                    if let Ok(mut state) = stdout_state.lock() {
                        state.camera_ready =
                            ready_source == capture_protocol::Source::Camera && device.is_some();
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::DeviceCapabilities(capabilities)))) => {
                    if let Ok(mut state) = stdout_state.lock() {
                        state.device_capabilities = Some(capabilities);
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::ConfigurationState(configuration)))) => {
                    if let Ok(mut state) = stdout_state.lock() {
                        state.configuration_state = Some(configuration);
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::ReplayAnalysisReady(ready)))) => {
                    if let Ok(mut state) = stdout_state.lock() {
                        state.replay_analysis_ready = Some(ready);
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::ReplayAnalysisProgressEvent(progress)))) => {
                    queue_replay_analysis_event(
                        &stdout_replay_analysis_events,
                        ReplayAnalysisEvent::Progress(progress),
                    );
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::ReplayAnalysisResult(result)))) => {
                    queue_replay_analysis_event(
                        &stdout_replay_analysis_events,
                        ReplayAnalysisEvent::Result(result),
                    );
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::Diagnostics(diagnostics)))) => {
                    if let Ok(mut state) = stdout_state.lock() {
                        if let Some(total) = diagnostics.acquisition.total_events {
                            state.total_events = state.total_events.max(total);
                        }
                        let failed_recording = state.diagnostics.as_ref().is_some_and(|previous| {
                            previous.recording.phase
                                == Some(capture_protocol::wire::RecordingPhase::Failed)
                        });
                        let reports_failure = diagnostics.recording.phase
                            == Some(capture_protocol::wire::RecordingPhase::Failed);
                        if !failed_recording || reports_failure {
                            state.diagnostics = Some(diagnostics);
                        }
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::Error { category, message }))) => {
                    if let Ok(mut state) = stdout_state.lock() {
                        state.push_session_error(&category, &message);
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::Finished {
                    total_events,
                    error,
                    ..
                }))) => {
                    if let Ok(mut state) = stdout_state.lock() {
                        state.total_events = state.total_events.max(total_events);
                        if let Some(error) = error {
                            state.push_session_error("worker_exit", &error);
                        }
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(_))) => stdout_latch.signal(WakeReason::StdoutState),
                Ok(Some(Err(error))) => {
                    if let Ok(mut state) = stdout_state.lock() {
                        state.error = Some(error.to_string());
                        state.stdout_eof = true;
                    }
                    stdout_latch.signal(WakeReason::StdoutEof);
                    break;
                }
                Ok(None) => {
                    if let Ok(mut state) = stdout_state.lock() {
                        state.stdout_eof = true;
                    }
                    stdout_latch.signal(WakeReason::StdoutEof);
                    break;
                }
                Err(error) => {
                    if let Ok(mut state) = stdout_state.lock() {
                        state.error = Some(format!("capture protocol read failed: {error}"));
                        state.stdout_eof = true;
                    }
                    stdout_latch.signal(WakeReason::StdoutEof);
                    break;
                }
            }
        }
    });
    let stderr_state = Arc::clone(&output_state);
    let stderr_latch = Arc::clone(&latch);
    let stderr_thread = thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut line = Vec::with_capacity(513);
        loop {
            use std::io::Read;
            line.clear();
            match (&mut reader).take(513).read_until(b'\n', &mut line) {
                Ok(0) => break,
                Ok(_) => {
                    if let Ok(mut state) = stderr_state.lock() {
                        state.push_stderr(String::from_utf8_lossy(&line).trim_end());
                    }
                    stderr_latch.signal(WakeReason::Stderr);
                }
                Err(error) => {
                    if let Ok(mut state) = stderr_state.lock() {
                        state.push_stderr(&format!("stderr read failed: {error}"));
                    }
                    stderr_latch.signal(WakeReason::Stderr);
                    break;
                }
            }
        }
        if let Ok(mut state) = stderr_state.lock() {
            state.stderr_eof = true;
        }
        stderr_latch.signal(WakeReason::StderrEof);
    });
    let child_status = Arc::new(Mutex::new(None));
    let waiter_status = Arc::clone(&child_status);
    let waiter_latch = Arc::clone(&latch);
    let child_thread = thread::spawn(move || {
        let status = child.wait().map_err(|error| error.to_string());
        if let Ok(mut slot) = waiter_status.lock() {
            *slot = Some(status);
        }
        waiter_latch.signal(WakeReason::ChildExit);
    });
    let (watchdog_cancel, watchdog_cancel_rx) = mpsc::channel();
    let mut watchdog_cancel_rx = Some(watchdog_cancel_rx);
    let mut stop_watchdog = None;
    let start = Instant::now();
    let mut stopping = false;
    let mut stop_timed_out = false;
    let mut exit = None;
    let mut stdout_eof = false;
    let mut stderr_eof = false;
    let mut total_events = 0u64;
    let mut last_rate_events = 0u64;
    let mut last_rate_at = start;
    let mut stderr_text = String::new();
    let mut protocol_error = None;
    set(&inner, &notifications, |snapshot| {
        snapshot.phase = Phase::Running;
        snapshot.message = "Running".into();
    });

    loop {
        let reasons = latch.wait(None).expect("event wait has no timeout");
        if WakeReason::Control.present(reasons) {
            loop {
                match control.try_recv() {
                    Ok(Control::Stop) => {
                        request_stop(
                            &process_id_text,
                            (native_shutdown && exit.is_none()).then_some(&mut child_stdin),
                            &inner,
                            &notifications,
                            &latch,
                            &mut watchdog_cancel_rx,
                            &mut stop_watchdog,
                            &mut stopping,
                            &mut stderr_text,
                            "Stopping and flushing…",
                        );
                    }
                    Ok(Control::Command(kind, path, accumulation_ms)) => {
                        let bytes = capture_protocol::encode_command(kind, &path, accumulation_ms);
                        if let Err(error) = child_stdin.send(&bytes) {
                            append_limited(
                                &mut stderr_text,
                                &format!("command write failed: {error}\n"),
                            );
                            set(&inner, &notifications, |snapshot| {
                                snapshot.message = format!("{} command failed", kind.label());
                            });
                        }
                    }
                    Ok(Control::Configuration(bytes, generation, request_id)) => {
                        if let Err(error) = child_stdin.send(&bytes) {
                            let message = format!("configuration request delivery failed: {error}");
                            append_limited(&mut stderr_text, &format!("{message}\n"));
                            set(&inner, &notifications, |snapshot| {
                                fail_pending_configuration(
                                    snapshot,
                                    (generation, request_id),
                                    &message,
                                );
                                snapshot.message = message.clone();
                            });
                        }
                    }
                    Ok(Control::ReplayAnalysis(bytes, generation, request_id)) => {
                        if let Err(error) = child_stdin.send(&bytes) {
                            let message =
                                format!("replay-analysis request delivery failed: {error}");
                            queue_replay_analysis_event(
                                &replay_analysis_events,
                                ReplayAnalysisEvent::Result(ReplayAnalysisResult {
                                    generation: crate::replay_analysis_ui::ReplaySessionGeneration(
                                        generation,
                                    ),
                                    request_id: crate::replay_analysis_ui::ReplayRequestId(
                                        request_id,
                                    ),
                                    outcome:
                                        crate::replay_analysis_ui::ReplayAnalysisOutcome::Rejected(
                                            message.clone(),
                                        ),
                                }),
                            );
                            append_limited(&mut stderr_text, &format!("{message}\n"));
                            set(&inner, &notifications, |snapshot| {
                                snapshot.message = message;
                            });
                        }
                    }
                    Ok(Control::ReplayExportCancel(bytes, generation, request_id)) => {
                        if let Err(error) = child_stdin.send(&bytes) {
                            let message =
                                format!("replay export cancellation delivery failed: {error}");
                            queue_replay_analysis_event(
                                &replay_analysis_events,
                                ReplayAnalysisEvent::Result(ReplayAnalysisResult {
                                    generation: crate::replay_analysis_ui::ReplaySessionGeneration(
                                        generation,
                                    ),
                                    request_id: crate::replay_analysis_ui::ReplayRequestId(
                                        request_id,
                                    ),
                                    outcome:
                                        crate::replay_analysis_ui::ReplayAnalysisOutcome::Rejected(
                                            message.clone(),
                                        ),
                                }),
                            );
                            append_limited(&mut stderr_text, &format!("{message}\n"));
                            set(&inner, &notifications, |snapshot| {
                                snapshot.message = message;
                            });
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        if !stopping {
                            request_stop(
                                &process_id_text,
                                (native_shutdown && exit.is_none()).then_some(&mut child_stdin),
                                &inner,
                                &notifications,
                                &latch,
                                &mut watchdog_cancel_rx,
                                &mut stop_watchdog,
                                &mut stopping,
                                &mut stderr_text,
                                "Supervisor shutdown requested",
                            );
                        }
                        break;
                    }
                }
            }
        }
        if WakeReason::Shutdown.present(reasons) && !stopping {
            request_stop(
                &process_id_text,
                (native_shutdown && exit.is_none()).then_some(&mut child_stdin),
                &inner,
                &notifications,
                &latch,
                &mut watchdog_cancel_rx,
                &mut stop_watchdog,
                &mut stopping,
                &mut stderr_text,
                "Supervisor shutdown requested",
            );
        }
        if WakeReason::StopWatchdog.present(reasons) && stopping && !stop_timed_out {
            let group = format!("-{process_id}");
            let _ = Command::new("/bin/kill")
                .args(["-s", "KILL", &group])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            stop_timed_out = true;
        }
        if WakeReason::ChildExit.present(reasons) {
            if let Some(status) = child_status.lock().expect("child status poisoned").take() {
                exit = Some(status);
                if !stopping {
                    request_stop(
                        &process_id_text,
                        (native_shutdown && exit.is_none()).then_some(&mut child_stdin),
                        &inner,
                        &notifications,
                        &latch,
                        &mut watchdog_cancel_rx,
                        &mut stop_watchdog,
                        &mut stopping,
                        &mut stderr_text,
                        "Closing inherited child pipes…",
                    );
                }
            }
        }

        let mut protocol_failure = None;
        if let Ok(mut state) = output_state.lock() {
            if let Some(frame) = state.frame.take() {
                set(&inner, &notifications, |snapshot| {
                    snapshot.frame = Some(Arc::new(frame));
                });
            }
            if let Some(diagnostics) = state.diagnostics.take() {
                let rate = diagnostics.acquisition.total_rate_hz;
                let output_bytes = diagnostics.recording.bytes_written;
                set(&inner, &notifications, |snapshot| {
                    snapshot.diagnostics = Some(diagnostics);
                    if launch.telemetry && rate.is_some() {
                        snapshot.event_rate = rate;
                    }
                    if let Some(bytes) = output_bytes {
                        snapshot.output_bytes = bytes;
                    }
                });
            }
            if let Some(configuration) = state.configuration_state.take() {
                set(&inner, &notifications, |snapshot| {
                    let _ = accept_configuration_state(snapshot, configuration);
                });
            }
            if let Some(ready) = state.replay_analysis_ready.take() {
                set(&inner, &notifications, |snapshot| {
                    if snapshot.source == Some(capture_protocol::Source::Replay) {
                        snapshot.replay_analysis_ready = Some(ready);
                    }
                });
            }
            if let Some(capabilities) = state.device_capabilities.take() {
                set(&inner, &notifications, |snapshot| {
                    snapshot.device_capabilities = Some(capabilities);
                });
            }
            if state.camera_ready {
                set(&inner, &notifications, |snapshot| {
                    snapshot.camera_ready = true
                });
            }
            total_events = total_events.max(state.total_events);
            if !state.session_errors.is_empty() {
                let mut session_errors = inner
                    .lock()
                    .expect("snapshot mutex poisoned")
                    .session_errors
                    .clone();
                while let Some(diagnostic) = state.session_errors.pop_front() {
                    if !session_errors.iter().any(|existing| {
                        existing.category == diagnostic.category
                            && existing.detail == diagnostic.detail
                    }) {
                        if session_errors.len() == MAX_SESSION_DIAGNOSTICS {
                            session_errors.remove(0);
                        }
                        session_errors.push(diagnostic);
                    }
                }
                set(&inner, &notifications, |snapshot| {
                    snapshot.session_errors = session_errors;
                });
            }
            let stderr = std::mem::take(&mut state.stderr);
            append_limited(&mut stderr_text, &stderr);
            stdout_eof |= state.stdout_eof;
            stderr_eof |= state.stderr_eof;
            if let Some(error) = state.error.take() {
                protocol_error = Some(error.clone());
                protocol_failure = Some(error);
            }
        }
        if let Some(error) = protocol_failure
            && !stopping
        {
            request_stop(
                &process_id_text,
                (native_shutdown && exit.is_none()).then_some(&mut child_stdin),
                &inner,
                &notifications,
                &latch,
                &mut watchdog_cancel_rx,
                &mut stop_watchdog,
                &mut stopping,
                &mut stderr_text,
                &format!("stdout protocol error: {error}"),
            );
        }
        if launch.telemetry && total_events > last_rate_events {
            let elapsed = last_rate_at.elapsed().as_secs_f64();
            if elapsed > 0.0 {
                let rate = total_events.saturating_sub(last_rate_events) as f64 / elapsed;
                set(&inner, &notifications, |snapshot| {
                    snapshot.event_rate = Some(rate);
                });
            }
            last_rate_events = total_events;
            last_rate_at = Instant::now();
        }
        let current_stderr = stderr_text.clone();
        set(&inner, &notifications, |snapshot| {
            snapshot.elapsed = start.elapsed();
            snapshot.total_events = total_events;
            if !current_stderr.is_empty() {
                snapshot.stderr = current_stderr;
            }
            if snapshot.phase == Phase::Starting {
                snapshot.phase = Phase::Running;
                snapshot.message = "Running".into();
            }
        });
        if exit.is_some() && stdout_eof && stderr_eof {
            let _ = watchdog_cancel.send(());
            break;
        }
    }

    let _ = stdout_thread.join();
    let _ = stderr_thread.join();
    let _ = child_thread.join();
    if let Some(watchdog) = stop_watchdog {
        let _ = watchdog.join();
    }
    let bytes = if launch.output.as_os_str().is_empty() {
        0
    } else {
        std::fs::metadata(&launch.output)
            .map(|metadata| metadata.len())
            .unwrap_or(0)
    };
    let final_status = exit.expect("terminal state requires child exit");
    let bytes = if launch.output.as_os_str().is_empty() {
        inner.lock().ok().map_or(0, |snapshot| {
            snapshot
                .diagnostics
                .as_ref()
                .and_then(|diagnostics| diagnostics.recording.bytes_written)
                .unwrap_or(snapshot.output_bytes)
        })
    } else {
        bytes
    };
    let final_stderr = stderr_text;
    let final_events = total_events;
    let has_session_errors = !inner
        .lock()
        .expect("snapshot mutex poisoned")
        .session_errors
        .is_empty();
    match final_status {
        Ok(status) => {
            let phase = if protocol_error.is_some()
                || has_session_errors
                || !status.success()
                || stop_timed_out
            {
                Phase::Error
            } else {
                Phase::Completed
            };
            let message = if let Some(error) = protocol_error {
                format!("stdout protocol error: {error}")
            } else if stop_timed_out {
                "Stop timed out; process group killed and child reaped".into()
            } else if stopping && status.success() {
                "Completed; output flushed and process reaped".into()
            } else if status.success() {
                "Completed".into()
            } else {
                format!("Process exited with {status}")
            };
            let phase_is_error = phase == Phase::Error;
            set(&inner, &notifications, |snapshot| {
                if let Some(request) = snapshot.pending_configuration_request {
                    let configuration_error = format!(
                        "camera worker exited before configuration request {} returned: {}",
                        request.1, message
                    );
                    fail_pending_configuration(snapshot, request, &configuration_error);
                }
                snapshot.output_bytes = bytes;
                snapshot.total_events = final_events;
                snapshot.replay_analysis_ready = None;
                snapshot.phase = phase;
                snapshot.message = message;
                snapshot.stderr = final_stderr.chars().take(STDERR_LIMIT).collect();
                if phase_is_error && snapshot.session_errors.is_empty() {
                    snapshot
                        .session_errors
                        .push(SessionDiagnostic::from_terminal(
                            snapshot.source,
                            &snapshot.message,
                        ));
                }
            });
        }
        Err(error) => {
            set(&inner, &notifications, |snapshot| {
                if let Some(request) = snapshot.pending_configuration_request {
                    let configuration_error = format!(
                        "camera worker could not be reaped before configuration request {} returned: {error}",
                        request.1
                    );
                    fail_pending_configuration(snapshot, request, &configuration_error);
                }
                snapshot.output_bytes = bytes;
                snapshot.total_events = final_events;
                snapshot.replay_analysis_ready = None;
                snapshot.phase = Phase::Error;
                snapshot.message = format!("Could not reap child: {error}");
                snapshot.stderr = final_stderr.chars().take(STDERR_LIMIT).collect();
                if snapshot.session_errors.is_empty() {
                    snapshot
                        .session_errors
                        .push(SessionDiagnostic::from_terminal(
                            snapshot.source,
                            &snapshot.message,
                        ));
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        path::Path,
        thread,
        time::{Duration, SystemTime, UNIX_EPOCH},
    };
    fn launch(args: &[&str], output: PathBuf) -> Launch {
        Launch {
            program: crate::backend_paths::python(),
            args: args.iter().map(|s| s.to_string()).collect(),
            output,
            telemetry: true,
        }
    }
    fn worker() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/capture_worker.py")
    }

    #[test]
    fn direct_child_exit_terminates_descendant_holding_inherited_pipes() {
        let script = r#"
import os, subprocess, sys
readiness_reader, readiness_writer = os.pipe()
descendant = r"import os,signal,sys; signal.signal(signal.SIGINT, lambda *_: None); signal.signal(signal.SIGTERM, lambda *_: (os.close(1), os.close(2), os._exit(0))); os.write(2, ('descendant-pid='+str(os.getpid())+'\n').encode()); os.write(int(sys.argv[1]), b'R'); os.close(int(sys.argv[1])); sys.stdin.buffer.read(1)"
subprocess.Popen([sys.executable, "-c", descendant, str(readiness_writer)], pass_fds=(readiness_writer,))
os.close(readiness_writer)
assert os.read(readiness_reader, 1) == b"R"
os.close(readiness_reader)
print("parent-exited-after-descendant-ready", file=sys.stderr, flush=True)
"#;
        let supervisor = Supervisor::new();
        let subscription = supervisor.subscribe();
        supervisor
            .start(Launch {
                program: crate::backend_paths::python(),
                args: vec!["-c".into(), script.into()],
                output: PathBuf::new(),
                telemetry: false,
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        let child_exited = wait_for_event(
            &supervisor,
            &subscription,
            deadline,
            |snapshot| {
                let reasons = supervisor.event_stats().processed_reasons;
                snapshot.phase == Phase::Stopping
                    && snapshot
                        .stderr
                        .contains("parent-exited-after-descendant-ready")
                    && snapshot.stderr.contains("descendant-pid=")
                    && WakeReason::ChildExit.present(reasons)
            },
            "direct-child exit did not begin shutdown while the descendant retained pipes",
        );
        let descendant_pid = child_exited
            .stderr
            .lines()
            .find_map(|line| line.strip_prefix("descendant-pid="))
            .expect("descendant PID was drained from stderr")
            .to_owned();
        let descendant_alive = Command::new("/bin/kill")
            .args(["-0", &descendant_pid])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(
            descendant_alive.success(),
            "descendant {descendant_pid} exited before its inherited pipes closed"
        );
        let before_eof = supervisor.event_stats().signaled_reasons;
        assert!(!WakeReason::StdoutEof.present(before_eof));
        assert!(!WakeReason::StderrEof.present(before_eof));
        let terminate_descendant = Command::new("/bin/kill")
            .args(["-s", "TERM", &descendant_pid])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(
            terminate_descendant.success(),
            "could not release descendant {descendant_pid} to close inherited pipes"
        );
        let terminal = wait_for_event(
            &supervisor,
            &subscription,
            deadline,
            |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
            "inherited child pipes did not drain after the descendant exited",
        );
        assert_eq!(terminal.phase, Phase::Completed, "{}", terminal.message);
        assert!(
            terminal.message.contains("process reaped"),
            "{}",
            terminal.message
        );
        assert!(
            terminal
                .stderr
                .contains("parent-exited-after-descendant-ready")
        );
        let stats = supervisor.event_stats();
        assert!(WakeReason::ChildExit.present(stats.processed_reasons));
        assert!(WakeReason::StdoutEof.present(stats.signaled_reasons));
        assert!(WakeReason::StderrEof.present(stats.signaled_reasons));
    }

    #[test]
    fn inherited_pipes_reach_eof_before_direct_child_exit() {
        let script = r#"
import os, subprocess, sys
readiness_reader, readiness_writer = os.pipe()
release_reader, release_writer = os.pipe()
descendant = "import os,sys; ready=int(sys.argv[1]); release=int(sys.argv[2]); print('descendant-pid='+str(os.getpid()), file=sys.stderr, flush=True); os.write(ready, b'R'); os.close(ready); os.close(1); os.close(2); os.read(release, 1)"
subprocess.Popen([sys.executable, "-c", descendant, str(readiness_writer), str(release_reader)], pass_fds=(readiness_writer, release_reader))
os.close(readiness_writer)
os.close(release_reader)
assert os.read(readiness_reader, 1) == b"R"
os.close(readiness_reader)
print("parent-pid="+str(os.getpid()), file=sys.stderr, flush=True)
os.close(1)
os.close(2)
sys.stdin.buffer.read(1)
"#;
        let supervisor = Supervisor::new();
        let subscription = supervisor.subscribe();
        supervisor
            .start(Launch {
                program: crate::backend_paths::python(),
                args: vec!["-c".into(), script.into()],
                output: PathBuf::new(),
                telemetry: false,
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        let pipes_closed = wait_for_event(
            &supervisor,
            &subscription,
            deadline,
            |snapshot| {
                let reasons = supervisor.event_stats().processed_reasons;
                WakeReason::StdoutEof.present(reasons)
                    && WakeReason::StderrEof.present(reasons)
                    && snapshot.stderr.contains("parent-pid=")
                    && snapshot.stderr.contains("descendant-pid=")
            },
            "inherited pipes did not reach EOF while the direct child remained alive",
        );
        assert_eq!(pipes_closed.phase, Phase::Running);
        let parent_pid = pipes_closed
            .stderr
            .lines()
            .find_map(|line| line.strip_prefix("parent-pid="))
            .expect("direct-child PID was drained from stderr")
            .to_owned();
        let descendant_pid = pipes_closed
            .stderr
            .lines()
            .find_map(|line| line.strip_prefix("descendant-pid="))
            .expect("descendant PID was drained from stderr")
            .to_owned();
        for (role, process_id) in [("direct child", parent_pid), ("descendant", descendant_pid)] {
            let alive = Command::new("/bin/kill")
                .args(["-0", &process_id])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap();
            assert!(alive.success(), "{role} {process_id} exited before release");
        }
        assert!(!WakeReason::ChildExit.present(supervisor.event_stats().processed_reasons));
        supervisor
            .command(UiCommand::StopRecording, String::new(), 50)
            .unwrap();
        let terminal = wait_for_event(
            &supervisor,
            &subscription,
            deadline,
            |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
            "direct child did not exit after its supervised command was delivered",
        );
        assert_eq!(terminal.phase, Phase::Completed, "{}", terminal.message);
        assert!(
            terminal.message.contains("process reaped"),
            "{}",
            terminal.message
        );
        let stats = supervisor.event_stats();
        assert!(WakeReason::ChildExit.present(stats.processed_reasons));
        assert!(WakeReason::StdoutEof.present(stats.processed_reasons));
        assert!(WakeReason::StderrEof.present(stats.processed_reasons));
    }

    #[test]
    fn texture_keeps_sparse_positive_and_negative_pixels() {
        let image = PreviewFrame::make_image(&[0, 1, 0, 2, 0, 0], 3, 2);
        let bytes = image.as_bytes(0).unwrap();
        assert_eq!(bytes.len(), 24);
        assert_eq!(&bytes[4..8], &[0, 184, 255, 255]);
        assert_eq!(&bytes[12..16], &[255, 205, 0, 255]);
        assert_eq!(
            bytes
                .chunks_exact(4)
                .filter(|p| p[0..3] == [0, 184, 255])
                .count(),
            1
        );
        assert_eq!(
            bytes
                .chunks_exact(4)
                .filter(|p| p[0..3] == [255, 205, 0])
                .count(),
            1
        );
    }
    fn wait(s: &Supervisor, phase: Phase) -> Snapshot {
        let subscription = s.subscribe();
        wait_for_event(
            s,
            &subscription,
            Instant::now() + Duration::from_secs(8),
            |snapshot| snapshot.phase == phase,
            "supervisor did not reach the requested phase",
        )
    }
    fn wait_frame(s: &Supervisor) {
        let subscription = s.subscribe();
        wait_for_synthetic_ready(s, &subscription);
        let snapshot = wait_for_event(
            s,
            &subscription,
            Instant::now() + Duration::from_secs(5),
            |snapshot| {
                snapshot.frame.is_some()
                    || matches!(snapshot.phase, Phase::Error | Phase::Completed)
            },
            "binary frame handshake timed out after acknowledged source startup",
        );
        assert!(snapshot.frame.is_some(), "{snapshot:?}");
    }

    fn wait_for_event(
        supervisor: &Supervisor,
        subscription: &SnapshotSubscription,
        deadline: Instant,
        predicate: impl Fn(&Snapshot) -> bool,
        message: &str,
    ) -> Snapshot {
        loop {
            let snapshot = supervisor.snapshot();
            if predicate(&snapshot) {
                return snapshot;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "{message}: {snapshot:?}");
            assert!(
                subscription.wait_timeout(remaining),
                "{message}: {snapshot:?}"
            );
        }
    }

    fn wait_for_initial_configuration(
        supervisor: &Supervisor,
        subscription: &SnapshotSubscription,
    ) -> Snapshot {
        let ready = wait_for_event(
            supervisor,
            subscription,
            Instant::now() + Duration::from_secs(30),
            |snapshot| {
                snapshot
                    .configuration_state
                    .as_ref()
                    .is_some_and(|state| state.session_generation > 0)
                    || matches!(snapshot.phase, Phase::Completed | Phase::Error)
            },
            "worker did not publish its startup identity",
        );
        assert!(
            ready
                .configuration_state
                .as_ref()
                .is_some_and(|state| state.session_generation > 0),
            "worker exited without its startup identity: {ready:?}"
        );
        ready
    }

    fn wait_for_synthetic_ready(supervisor: &Supervisor, subscription: &SnapshotSubscription) {
        let ready = wait_for_initial_configuration(supervisor, subscription);
        assert_eq!(
            ready
                .configuration_state
                .as_ref()
                .unwrap()
                .session_generation,
            1,
            "worker must acknowledge its own initial configuration"
        );
        assert_eq!(ready.phase, Phase::Running, "{ready:?}");
    }

    fn frame_message(sequence: u64, pixels: &[u8]) -> Vec<u8> {
        let mut builder = flatbuffers::FlatBufferBuilder::new();
        let pixels = builder.create_vector(pixels);
        let frame = capture_protocol::wire::Frame::create(
            &mut builder,
            &capture_protocol::wire::FrameArgs {
                sequence,
                width: 2,
                height: 1,
                sensor_width: 2,
                sensor_height: 1,
                sensor_clock_us: sequence,
                pixels: Some(pixels),
            },
        );
        let envelope = capture_protocol::wire::Envelope::create(
            &mut builder,
            &capture_protocol::wire::EnvelopeArgs {
                version: 1,
                payload_type: capture_protocol::wire::Payload::Frame,
                payload: Some(frame.as_union_value()),
            },
        );
        builder.finish_size_prefixed(envelope, Some("PCAP"));
        builder.finished_data().to_vec()
    }

    fn error_message(category: &str, message: &str) -> Vec<u8> {
        let mut builder = flatbuffers::FlatBufferBuilder::new();
        let category = builder.create_string(category);
        let message = builder.create_string(message);
        let error = capture_protocol::wire::SessionError::create(
            &mut builder,
            &capture_protocol::wire::SessionErrorArgs {
                category: Some(category),
                message: Some(message),
            },
        );
        let envelope = capture_protocol::wire::Envelope::create(
            &mut builder,
            &capture_protocol::wire::EnvelopeArgs {
                version: 1,
                payload_type: capture_protocol::wire::Payload::SessionError,
                payload: Some(error.as_union_value()),
            },
        );
        builder.finish_size_prefixed(envelope, Some("PCAP"));
        builder.finished_data().to_vec()
    }

    fn finished_message(total_events: u64) -> Vec<u8> {
        let mut builder = flatbuffers::FlatBufferBuilder::new();
        let finished = capture_protocol::wire::SessionFinished::create(
            &mut builder,
            &capture_protocol::wire::SessionFinishedArgs {
                total_events,
                elapsed_seconds: 0.1,
                error: None,
            },
        );
        let envelope = capture_protocol::wire::Envelope::create(
            &mut builder,
            &capture_protocol::wire::EnvelopeArgs {
                version: 1,
                payload_type: capture_protocol::wire::Payload::SessionFinished,
                payload: Some(finished.as_union_value()),
            },
        );
        builder.finish_size_prefixed(envelope, Some("PCAP"));
        builder.finished_data().to_vec()
    }

    fn child_for_bytes(bytes: &[u8], tail: &str) -> Vec<String> {
        let hex = bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        vec![
            "-c".into(),
            format!(
                "import sys; sys.stdout.buffer.write(bytes.fromhex('{hex}')); sys.stdout.flush(); {tail}"
            ),
        ]
    }

    #[test]
    fn real_child_error_packets_are_typed_deduplicated_and_not_joined_with_stderr() {
        let cause = "EVK4: device not found; EVK3 HD: device not found";
        let mut bytes = error_message("camera_unavailable", cause);
        bytes.extend(error_message("camera_unavailable", cause));
        bytes.extend(error_message("camera_busy", cause));
        let args = child_for_bytes(
            &bytes,
            "print('native_worker: duplicated detail', file=sys.stderr, flush=True)",
        );
        let supervisor = Supervisor::new();
        let subscription = supervisor.subscribe();
        supervisor
            .start_source(
                Launch {
                    program: crate::backend_paths::python(),
                    args,
                    output: PathBuf::new(),
                    telemetry: false,
                },
                Some(capture_protocol::Source::Camera),
            )
            .unwrap();
        let snapshot = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(8),
            |snapshot| snapshot.phase == Phase::Error && snapshot.session_errors.len() == 2,
            "camera error packet was not retained as one typed diagnostic",
        );
        assert_eq!(
            snapshot.session_errors[0].kind,
            crate::session_diagnostics::DiagnosticKind::CameraUnavailable
        );
        assert_eq!(snapshot.session_errors[0].detail, cause);
        assert_eq!(
            snapshot.session_errors[1].kind,
            crate::session_diagnostics::DiagnosticKind::CameraBusy
        );
        assert!(snapshot.stderr.contains("duplicated detail"));
        assert!(!snapshot.message.contains(cause));
        let primary = SessionDiagnostic::primary(&snapshot.session_errors).unwrap();
        assert_eq!(primary.title(), "No camera connected");
        assert_eq!(primary.copy_text().matches(cause).count(), 1);
    }

    #[test]
    fn reader_state_caps_diagnostic_count_and_deduplicates_category_and_cause() {
        let mut state = ReaderState::default();
        state.push_session_error("camera_unavailable", "same cause");
        state.push_session_error("camera_unavailable", "same cause");
        assert_eq!(state.session_errors.len(), 1);
        state.push_session_error("camera_busy", "same cause");
        assert_eq!(state.session_errors.len(), 2);
        for index in 0..(MAX_SESSION_DIAGNOSTICS + 4) {
            state.push_session_error("camera_read", &format!("read error {index}"));
        }
        assert_eq!(state.session_errors.len(), MAX_SESSION_DIAGNOSTICS);
        assert!(
            state
                .session_errors
                .iter()
                .all(|diagnostic| diagnostic.detail.len()
                    <= crate::session_diagnostics::MAX_DIAGNOSTIC_DETAIL_BYTES)
        );
    }

    #[test]
    fn retry_and_source_restart_clear_the_previous_error_set() {
        let mut bytes = error_message("camera_unavailable", "fixture: no camera");
        let supervisor = Supervisor::new();
        let subscription = supervisor.subscribe();
        let launch = |bytes: &[u8]| Launch {
            program: crate::backend_paths::python(),
            args: child_for_bytes(bytes, ""),
            output: PathBuf::new(),
            telemetry: false,
        };
        supervisor
            .start_source(launch(&bytes), Some(capture_protocol::Source::Camera))
            .unwrap();
        let first = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(8),
            |snapshot| snapshot.phase == Phase::Error && !snapshot.session_errors.is_empty(),
            "fixture camera error did not reach terminal state",
        );
        assert_eq!(first.session_errors.len(), 1);

        supervisor
            .start_source(launch(&[]), Some(capture_protocol::Source::Camera))
            .unwrap();
        let retry = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(8),
            |snapshot| snapshot.phase == Phase::Completed,
            "camera retry fixture did not complete",
        );
        assert!(retry.session_errors.is_empty());

        bytes = error_message("camera_busy", "fixture: busy");
        supervisor
            .start_source(launch(&bytes), Some(capture_protocol::Source::Camera))
            .unwrap();
        let second = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(8),
            |snapshot| snapshot.phase == Phase::Error && !snapshot.session_errors.is_empty(),
            "second fixture error did not reach terminal state",
        );
        assert_eq!(
            second.session_errors[0].kind,
            crate::session_diagnostics::DiagnosticKind::CameraBusy
        );

        supervisor
            .start_source(launch(&[]), Some(capture_protocol::Source::Synthetic))
            .unwrap();
        let changed_source = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(8),
            |snapshot| snapshot.phase == Phase::Completed,
            "source restart fixture did not complete",
        );
        assert_eq!(
            changed_source.source,
            Some(capture_protocol::Source::Synthetic)
        );
        assert!(changed_source.session_errors.is_empty());
    }

    fn decoded_event_count(path: &std::path::Path) -> u64 {
        let script = "import pathlib,sys; sys.path.insert(0,sys.argv[2]); from mcap.reader import make_reader; from capture_data import unpack_event_batch; f=open(sys.argv[1],'rb'); print(sum(len(unpack_event_batch(message.data)[0]) for _,_,message in make_reader(f).iter_messages(topics=['/events'])))";
        let output = Command::new(crate::backend_paths::python())
            .args(["-I", "-B", "-c", script])
            .arg(path)
            .arg(worker().parent().unwrap())
            .output()
            .expect("launch independent MCAP decoder");
        assert!(
            output.status.success(),
            "MCAP decoder failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }
    fn replay_recording(path: &Path) -> (u64, u64) {
        let script = r#"import pathlib,sys,numpy as np
sys.path.insert(0,sys.argv[2])
from capture_data import EventBatch,RecordingSink,TriggerBatch
path=pathlib.Path(sys.argv[1])
sink=RecordingSink(path,'Synthetic replay fixture','fixture-serial',32,24,'synthetic')
first=EventBatch(np.array([100,110],dtype=np.uint64),np.array([1,2],dtype=np.uint16),np.array([1,2],dtype=np.uint16),np.array([1,0],dtype=np.uint8))
second=EventBatch(np.array([120,130],dtype=np.uint64),np.array([3,4],dtype=np.uint16),np.array([3,4],dtype=np.uint16),np.array([1,1],dtype=np.uint8))
triggers=TriggerBatch(np.array([130,130],dtype=np.uint64),np.array([0,1],dtype=np.uint8),np.array([1,0],dtype=np.uint8))
sink.submit('/events',110,first.encode())
sink.submit('/events',130,second.encode())
sink.submit('/triggers',130,triggers.encode())
sink.finish()
print(f'{sink.events_written},{sink.triggers_written}')"#;
        let output = Command::new(crate::backend_paths::python())
            .args(["-I", "-B", "-c", script])
            .arg(path)
            .arg(worker().parent().unwrap())
            .output()
            .expect("launch production MCAP fixture writer");
        assert!(
            output.status.success(),
            "MCAP fixture writer failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let counts = String::from_utf8(output.stdout).unwrap();
        let (events, triggers) = counts.trim().split_once(',').unwrap();
        (events.parse().unwrap(), triggers.parse().unwrap())
    }
    fn file_sha256(path: &Path) -> String {
        let script = "import hashlib,pathlib,sys; print(hashlib.sha256(pathlib.Path(sys.argv[1]).read_bytes()).hexdigest())";
        let output = Command::new(crate::backend_paths::python())
            .args(["-I", "-B", "-c", script])
            .arg(path)
            .output()
            .expect("hash replay input");
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }
    fn directory_entries(path: &Path) -> Vec<std::ffi::OsString> {
        let mut entries = fs::read_dir(path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        entries.sort();
        entries
    }
    #[test]
    fn preview_texture_uses_gpui_bgra_polarity_colors() {
        let image = PreviewFrame::make_image(&[0, 1, 2], 3, 1);
        assert_eq!(
            image.as_bytes(0).unwrap(),
            &[0, 0, 0, 255, 0, 184, 255, 255, 255, 205, 0, 255]
        );
    }

    #[test]
    fn demo_starts_emits_preview_and_stops_flushes_reaps() {
        let dir = std::env::temp_dir().join(format!("gpui-demo-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let out = dir.join("demo.mcap");
        let s = Supervisor::new();
        s.start(launch(
            &[
                worker().to_str().unwrap(),
                "synthetic",
                "--output",
                out.to_str().unwrap(),
                "--duration",
                "30",
            ],
            out.clone(),
        ))
        .unwrap();
        let running = wait(&s, Phase::Running);
        wait_frame(&s);
        s.stop();
        let done = wait(&s, Phase::Completed);
        assert!(done.output_bytes > 70);
        assert_eq!(decoded_event_count(&out), done.total_events);
        assert_eq!(done.output_bytes, fs::metadata(&out).unwrap().len());
        let _ = fs::remove_dir_all(dir);
        let _ = running;
    }
    #[test]
    fn synthetic_child_publishes_final_count_and_image_without_output_file() {
        let mut encoded = frame_message(1, &[1, 2]);
        encoded.extend(finished_message(2));
        let supervisor = Supervisor::new();
        supervisor
            .start(Launch {
                program: crate::backend_paths::python(),
                args: child_for_bytes(&encoded, "sys.exit(0)"),
                output: PathBuf::new(),
                telemetry: false,
            })
            .unwrap();
        let done = wait(&supervisor, Phase::Completed);
        assert_eq!(done.total_events, 2);
        assert_eq!(done.output_bytes, 0);
        let frame = done
            .frame
            .expect("replay frame must be published before completion");
        assert_eq!((frame.width, frame.height), (2, 1));
        assert_eq!(frame.pixels, [1, 2]);
    }
    #[test]
    fn actual_python_worker_replays_production_mcap_to_eof() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory =
            std::env::temp_dir().join(format!("gpui replay ü {} {unique}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let input = directory.join("recording with spaces ü.mcap");
        let (expected_events, expected_triggers) = replay_recording(&input);
        assert_eq!((expected_events, expected_triggers), (4, 2));
        let before_hash = file_sha256(&input);
        let before_entries = directory_entries(&directory);
        let worker_path = worker();
        let args = [
            "-I",
            "-B",
            worker_path.to_str().unwrap(),
            "replay",
            "--input",
            input.to_str().unwrap(),
            "--accumulation-ms",
            "50",
        ];
        let supervisor = Supervisor::new();
        let subscription = supervisor.subscribe();
        supervisor.start(launch(&args, PathBuf::new())).unwrap();
        wait_for_initial_configuration(&supervisor, &subscription);
        let done = wait(&supervisor, Phase::Completed);
        assert_eq!(done.total_events, expected_events);
        assert_eq!(done.output_bytes, 0);
        let frame = done
            .frame
            .expect("replay must flush its final rendered frame");
        assert_eq!((frame.width, frame.height), (32, 24));
        assert_eq!((frame.sensor_width, frame.sensor_height), (32, 24));
        assert!(frame.pixels.iter().any(|pixel| *pixel != 0));
        assert_eq!(file_sha256(&input), before_hash);
        assert_eq!(directory_entries(&directory), before_entries);
        fs::remove_dir_all(directory).unwrap();
    }
    fn replay_analysis_launch(input: &Path) -> Launch {
        Launch {
            program: crate::backend_paths::python(),
            args: [
                "-I".to_owned(),
                "-B".to_owned(),
                worker().to_string_lossy().into_owned(),
                "replay".to_owned(),
                "--input".to_owned(),
                input.to_string_lossy().into_owned(),
                "--accumulation-ms".to_owned(),
                "50".to_owned(),
                "--replay-analysis".to_owned(),
            ]
            .into(),
            output: PathBuf::new(),
            telemetry: true,
        }
    }

    fn wait_for_replay_result(
        supervisor: &Supervisor,
        subscription: &SnapshotSubscription,
        generation: u64,
        request_id: u64,
        deadline: Instant,
    ) -> ReplayAnalysisResult {
        loop {
            if let Some(result) = supervisor
                .take_replay_analysis_events()
                .into_iter()
                .find_map(|event| match event {
                    ReplayAnalysisEvent::Result(result)
                        if result.generation.0 == generation
                            && result.request_id.0 == request_id =>
                    {
                        Some(result)
                    }
                    _ => None,
                })
            {
                return result;
            }
            let snapshot = supervisor.snapshot();
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "replay acknowledgement {generation}/{request_id} timed out: {:?}",
                snapshot
            );
            assert!(
                subscription.wait_timeout(remaining),
                "replay acknowledgement {generation}/{request_id} produced no supervisor event: {:?}",
                supervisor.snapshot()
            );
        }
    }

    #[test]
    fn actual_python_worker_replay_analysis_handshakes_dispatches_after_eof_and_reopens() {
        for _ in 0..8 {
            replay_analysis_handshake_and_reopen_cycle();
        }
    }

    fn replay_analysis_handshake_and_reopen_cycle() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "gpui analysis replay ü {} {unique}",
            std::process::id()
        ));
        fs::create_dir(&directory).unwrap();
        let directory = directory.canonicalize().unwrap();
        let input = directory.join("analysis source with spaces ü.mcap");
        let export = directory.join("analysis exported clip.mcap");
        let (expected_events, expected_triggers) = replay_recording(&input);
        assert_eq!((expected_events, expected_triggers), (4, 2));
        let before_hash = file_sha256(&input);
        let supervisor = Supervisor::new();
        let subscription = supervisor.subscribe();
        supervisor
            .start_source(
                replay_analysis_launch(&input),
                Some(capture_protocol::Source::Replay),
            )
            .unwrap();
        let ready_snapshot = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(20),
            |snapshot| snapshot.phase == Phase::Running && snapshot.replay_analysis_ready.is_some(),
            "production replay worker did not provide validated analysis readiness",
        );
        let ready = ready_snapshot
            .replay_analysis_ready
            .expect("validated replay readiness was observed");
        let generation = ready.generation.0;
        assert_ne!(generation, 0);
        assert_eq!(
            ready.snapshot.timeline.source_path,
            input.canonicalize().unwrap()
        );
        let eof_snapshot = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(20),
            |snapshot| snapshot.phase == Phase::Running && snapshot.total_events == expected_events,
            "replay did not consume its MCAP through EOF while retaining the analysis session",
        );
        assert_eq!(eof_snapshot.phase, Phase::Running);
        assert!(eof_snapshot.replay_analysis_ready.is_some());

        let stale_request = ReplayAnalysisRequest {
            generation: crate::replay_analysis_ui::ReplaySessionGeneration(generation + 1),
            request_id: crate::replay_analysis_ui::ReplayRequestId(1),
            input_path: input.clone(),
            operation: ReplayOperation::SetPlayback { playing: false },
        };
        assert!(
            supervisor
                .submit_replay_analysis_request(stale_request)
                .unwrap_err()
                .contains("stale")
        );

        supervisor
            .submit_replay_analysis_request(ReplayAnalysisRequest {
                generation: ready.generation,
                request_id: crate::replay_analysis_ui::ReplayRequestId(1),
                input_path: input.clone(),
                operation: ReplayOperation::SetPlayback { playing: false },
            })
            .unwrap_or_else(|error| {
                panic!(
                    "replay pause admission failed: {error}; snapshot={:?}",
                    supervisor.snapshot()
                )
            });
        let paused = wait_for_replay_result(
            &supervisor,
            &subscription,
            generation,
            1,
            Instant::now() + Duration::from_secs(20),
        );
        let crate::replay_analysis_ui::ReplayAnalysisOutcome::Applied {
            snapshot: paused_snapshot,
            ..
        } = paused.outcome
        else {
            panic!("playback pause was not acknowledged by the replay worker: {paused:?}");
        };
        assert!(!paused_snapshot.timeline.playing);

        supervisor
            .submit_replay_analysis_request(ReplayAnalysisRequest {
                generation: ready.generation,
                request_id: crate::replay_analysis_ui::ReplayRequestId(2),
                input_path: input.clone(),
                operation: ReplayOperation::Seek {
                    sensor_time_us: 110,
                    reset_temporal_state: true,
                },
            })
            .unwrap();
        let sought = wait_for_replay_result(
            &supervisor,
            &subscription,
            generation,
            2,
            Instant::now() + Duration::from_secs(20),
        );
        let crate::replay_analysis_ui::ReplayAnalysisOutcome::Applied {
            snapshot: sought_snapshot,
            temporal_state_reset,
        } = sought.outcome
        else {
            panic!("seek was not acknowledged by the replay worker: {sought:?}");
        };
        assert_eq!(sought_snapshot.timeline.cursor_us, 110);
        assert!(temporal_state_reset);

        let filters = crate::replay_analysis_ui::ReplayFilterChain {
            filters: vec![crate::replay_analysis_ui::ReplayFilterSpec::Polarity(
                crate::replay_analysis_ui::PolarityFilter {
                    include_on: true,
                    include_off: false,
                },
            )],
        };
        supervisor
            .submit_replay_analysis_request(ReplayAnalysisRequest {
                generation: ready.generation,
                request_id: crate::replay_analysis_ui::ReplayRequestId(3),
                input_path: input.clone(),
                operation: ReplayOperation::SetFilters {
                    filters: filters.clone(),
                    preserve_original_events: true,
                    reset_temporal_state: true,
                },
            })
            .unwrap();
        let filtered = wait_for_replay_result(
            &supervisor,
            &subscription,
            generation,
            3,
            Instant::now() + Duration::from_secs(20),
        );
        let crate::replay_analysis_ui::ReplayAnalysisOutcome::Applied {
            snapshot: filtered_snapshot,
            ..
        } = filtered.outcome
        else {
            panic!("filter update was not acknowledged by the replay worker: {filtered:?}");
        };
        assert_eq!(filtered_snapshot.filters, filters);

        let range = crate::replay_analysis_ui::SensorTimeRange::new(100, 131).unwrap();
        supervisor
            .submit_replay_analysis_request(ReplayAnalysisRequest {
                generation: ready.generation,
                request_id: crate::replay_analysis_ui::ReplayRequestId(4),
                input_path: input.clone(),
                operation: ReplayOperation::ExportClip {
                    range,
                    mode: crate::replay_analysis_ui::ClipExportMode::OriginalEvents,
                    filter_specs: crate::replay_analysis_ui::ReplayFilterChain::empty(),
                    output_path: export.clone(),
                    source_generation: ready.generation,
                },
            })
            .unwrap();
        let exported = wait_for_replay_result(
            &supervisor,
            &subscription,
            generation,
            4,
            Instant::now() + Duration::from_secs(20),
        );
        let crate::replay_analysis_ui::ReplayAnalysisOutcome::Exported(receipt) = exported.outcome
        else {
            panic!("clip export was not acknowledged by the replay worker: {exported:?}");
        };
        assert_eq!(receipt.events_written, expected_events);
        assert_eq!(receipt.triggers_written, expected_triggers);
        assert_eq!(receipt.output_path, export);
        assert_eq!(decoded_event_count(&receipt.output_path), expected_events);
        assert_eq!(file_sha256(&input), before_hash);

        supervisor.stop();
        let stopped = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(10),
            |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
            "replay analysis stop did not drain pipes and reap its worker",
        );
        assert_eq!(stopped.phase, Phase::Completed, "{}", stopped.message);

        assert!(stopped.replay_analysis_ready.is_none());
        assert!(
            supervisor
                .submit_replay_analysis_request(ReplayAnalysisRequest {
                    generation: ready.generation,
                    request_id: crate::replay_analysis_ui::ReplayRequestId(5),
                    input_path: input.clone(),
                    operation: ReplayOperation::SetPlayback { playing: true },
                })
                .unwrap_err()
                .contains("active replay")
        );

        supervisor
            .start_source(
                replay_analysis_launch(&input),
                Some(capture_protocol::Source::Replay),
            )
            .unwrap();
        let reopened_snapshot = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(20),
            |snapshot| snapshot.phase == Phase::Running && snapshot.replay_analysis_ready.is_some(),
            "reopened replay did not establish a new analysis readiness handshake",
        );
        let reopened = reopened_snapshot
            .replay_analysis_ready
            .expect("reopened replay readiness was observed");
        assert_ne!(reopened.generation, ready.generation);
        assert_eq!(
            reopened.snapshot.timeline.source_path,
            input.canonicalize().unwrap()
        );
        assert!(
            supervisor
                .submit_replay_analysis_request(ReplayAnalysisRequest {
                    generation: ready.generation,
                    request_id: crate::replay_analysis_ui::ReplayRequestId(1),
                    input_path: input.clone(),
                    operation: ReplayOperation::Seek {
                        sensor_time_us: 120,
                        reset_temporal_state: true,
                    },
                })
                .unwrap_err()
                .contains("stale")
        );
        supervisor
            .submit_replay_analysis_request(ReplayAnalysisRequest {
                generation: reopened.generation,
                request_id: crate::replay_analysis_ui::ReplayRequestId(1),
                input_path: input.clone(),
                operation: ReplayOperation::Seek {
                    sensor_time_us: 120,
                    reset_temporal_state: true,
                },
            })
            .unwrap();
        let reopened_seek = wait_for_replay_result(
            &supervisor,
            &subscription,
            reopened.generation.0,
            1,
            Instant::now() + Duration::from_secs(20),
        );
        assert!(matches!(
            reopened_seek.outcome,
            crate::replay_analysis_ui::ReplayAnalysisOutcome::Applied { .. }
        ));
        supervisor.stop();
        let reopened_stopped = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(10),
            |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
            "reopened replay did not cleanly stop",
        );
        assert_eq!(
            reopened_stopped.phase,
            Phase::Completed,
            "{}; worker diagnostics: {}",
            reopened_stopped.message,
            reopened_stopped.stderr
        );
        assert!(reopened_stopped.replay_analysis_ready.is_none());
        assert_eq!(file_sha256(&input), before_hash);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn malformed_analysis_replay_fails_without_ready_and_drains_pipes() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "gpui malformed replay ü {} {unique}",
            std::process::id()
        ));
        fs::create_dir(&directory).unwrap();
        let input = directory.join("malformed replay.mcap");
        fs::write(&input, b"not an MCAP recording").unwrap();
        let supervisor = Supervisor::new();
        let subscription = supervisor.subscribe();
        supervisor
            .start_source(
                replay_analysis_launch(&input),
                Some(capture_protocol::Source::Replay),
            )
            .unwrap();
        let failed = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(20),
            |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
            "malformed MCAP replay did not report a terminal worker result",
        );
        assert_eq!(failed.phase, Phase::Error, "{}", failed.message);
        assert!(failed.replay_analysis_ready.is_none());
        let diagnostic = failed
            .session_errors
            .iter()
            .find(|diagnostic| diagnostic.category == "acquisition")
            .expect("malformed replay must retain its structured acquisition error");
        assert!(!diagnostic.detail.is_empty());
        assert!(!failed.stderr.contains("acquisition:"));
        assert_eq!(failed.output_bytes, 0);
        assert_eq!(fs::read(&input).unwrap(), b"not an MCAP recording");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn python_initial_capabilities_and_configuration_packets_reach_supervisor_intake() {
        let script = r#"
import sys, time
sys.path.insert(0, sys.argv[1])
from capture_worker import OutputWriter, _publish_initial_configuration
from configuration import RecordingPhase, RecordingState, TransportOptions, VisualizationSettings
from control_transport import initial_configuration_state
from device_controls import DeviceControls
session_generation = time.time_ns()
transport = TransportOptions()
visualization = VisualizationSettings()
recording = RecordingState(phase=RecordingPhase.IDLE, session_generation=session_generation)
controls = DeviceControls(
    session_generation,
    active_transport=transport,
    visualization=visualization,
    initial_application_shadow=None,
    bias_bounds=None,
)
state = initial_configuration_state(
    session_generation=session_generation,
    transport=transport,
    visualization=visualization,
    recording=recording,
    initial_application_shadow=None,
)
output = OutputWriter()
_publish_initial_configuration(output, controls, state)
if not output.finish():
    raise SystemExit("initial capability/state delivery failed")
"#;
        let source_directory = worker().parent().unwrap().to_string_lossy().into_owned();
        let supervisor = Supervisor::new();
        let subscription = supervisor.subscribe();
        supervisor
            .start(Launch {
                program: crate::backend_paths::python(),
                args: vec![
                    "-I".into(),
                    "-B".into(),
                    "-c".into(),
                    script.into(),
                    source_directory,
                ],
                output: PathBuf::new(),
                telemetry: false,
            })
            .unwrap();
        wait_for_initial_configuration(&supervisor, &subscription);
        let snapshot = wait(&supervisor, Phase::Completed);
        assert!(!snapshot.camera_ready);
        assert_eq!(snapshot.source, None);
        let capabilities = snapshot.device_capabilities.unwrap();
        assert_eq!(capabilities.attributes.len(), 43);
        assert!(capabilities.attributes[..13].iter().all(|attribute| {
            attribute.bounds.knowledge == capture_protocol::wire::ConstraintKnowledge::Unknown
        }));
        let state = snapshot.configuration_state.unwrap();
        assert!(state.session_generation > 0);
        assert_eq!(state.recording.session_generation, state.session_generation);
        assert_eq!(state.request_id, 1);
        assert_eq!(
            state.apply_status,
            capture_protocol::wire::ApplyStatus::NotRequested
        );
        assert_eq!(
            state.readback_mode,
            capture_protocol::wire::ReadbackMode::Unavailable
        );
        assert_eq!(state.acknowledged_request_id, 0);
        assert_eq!(state.current, None);
        assert_eq!(state.applied, None);
        assert_ne!(state.session_generation, state.request_id);
    }

    #[test]
    fn spawn_failure_surfaces() {
        let s = Supervisor::new();
        s.start(Launch {
            program: PathBuf::from("/no/such/program"),
            args: vec![],
            output: PathBuf::new(),
            telemetry: false,
        })
        .unwrap();
        let result = wait(&s, Phase::Error);
        assert!(result.message.contains("Could not start"));
    }
    #[test]
    fn worker_error_and_stderr_are_surfaced() {
        let encoded = error_message("recording", "fixture injected writer failure");
        let args = child_for_bytes(
            &encoded,
            "print('fixture child stderr', file=sys.stderr, flush=True); sys.exit(7)",
        );
        let s = Supervisor::new();
        s.start(Launch {
            program: crate::backend_paths::python(),
            args,
            output: PathBuf::new(),
            telemetry: false,
        })
        .unwrap();
        let result = wait(&s, Phase::Error);
        assert!(result.message.contains("exit status: 7"));
        assert_eq!(result.session_errors.len(), 1);
        let diagnostic = &result.session_errors[0];
        assert_eq!(diagnostic.category, "recording");
        assert_eq!(diagnostic.detail, "fixture injected writer failure");
        assert_eq!(
            diagnostic.severity(),
            crate::session_diagnostics::DiagnosticSeverity::DataIntegrity
        );
        assert!(!result.stderr.contains("fixture injected writer failure"));
        assert!(result.stderr.contains("fixture child stderr"));
    }

    #[test]
    fn multibyte_and_invalid_stderr_are_drained_through_the_final_diagnostic() {
        let supervisor = Supervisor::new();
        supervisor.start(Launch {
            program: crate::backend_paths::python(),
            args: vec!["-c".into(), "import os; os.write(2, ('🧪' * 400).encode() + b'\\xff\\nfinal-diagnostic-sentinel\\n')".into()],
            output: PathBuf::new(),
            telemetry: false,
        }).unwrap();
        let snapshot = wait(&supervisor, Phase::Completed);
        assert!(
            snapshot.stderr.contains("final-diagnostic-sentinel"),
            "{}",
            snapshot.stderr
        );
        assert!(snapshot.stderr.len() <= STDERR_LIMIT);
    }

    #[test]
    fn stalled_control_reader_cannot_defeat_stop_deadline_or_reaping() {
        let supervisor = Supervisor::new();
        let subscription = supervisor.subscribe();
        supervisor.start(Launch {
            program: crate::backend_paths::python(),
            args: vec!["-c".into(), "import os,signal,sys; signal.signal(signal.SIGINT, lambda *_: None); signal.alarm(12); print('stalled-control-pid=' + str(os.getpid()), file=sys.stderr, flush=True); signal.pause(); signal.pause()".into()],
            output: PathBuf::new(),
            telemetry: false,
        }).unwrap();
        let started = Instant::now();
        let deadline = started + Duration::from_secs(8);
        let ready = wait_for_event(
            &supervisor,
            &subscription,
            deadline,
            |snapshot| snapshot.stderr.contains("stalled-control-pid="),
            "stalled control fixture did not start",
        );
        let pid: i32 = ready
            .stderr
            .lines()
            .find_map(|line| line.strip_prefix("stalled-control-pid="))
            .unwrap()
            .parse()
            .unwrap();
        supervisor
            .control
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .try_send(Control::Configuration(
                vec![0; capture_protocol::MAX_ENVELOPE_BYTES],
                1,
                2,
            ))
            .unwrap();
        supervisor.signal_worker(WakeReason::Control);
        supervisor.stop();
        let terminal = wait_for_event(
            &supervisor,
            &subscription,
            deadline,
            |snapshot| {
                !matches!(
                    snapshot.phase,
                    Phase::Starting | Phase::Running | Phase::Stopping
                )
            },
            "stalled control fixture survived the stop deadline",
        );
        assert!(started.elapsed() < Duration::from_secs(8));
        assert_eq!(terminal.phase, Phase::Error);
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
    }
    #[test]
    fn duplicate_start_is_rejected() {
        let output =
            std::env::temp_dir().join(format!("gpui-duplicate-{}.mcap", std::process::id()));
        let s = Supervisor::new();
        s.start(launch(
            &[
                worker().to_str().unwrap(),
                "synthetic",
                "--output",
                output.to_str().unwrap(),
                "--duration",
                "3",
            ],
            output.clone(),
        ))
        .unwrap();
        wait_frame(&s);
        assert!(s.start(launch(&[], PathBuf::new())).is_err());
        s.stop();
        let _ = wait(&s, Phase::Completed);
    }
    #[test]
    fn preview_is_bounded_under_overflow() {
        let mut encoded = Vec::new();
        for sequence in 1..=1024 {
            encoded.extend(frame_message(sequence, &[1, 2]));
        }
        let s = Supervisor::new();
        s.start(Launch {
            program: crate::backend_paths::python(),
            args: child_for_bytes(&encoded, "sys.exit(0)"),
            output: PathBuf::new(),
            telemetry: false,
        })
        .unwrap();
        let done = wait(&s, Phase::Completed);
        let frame = done
            .frame
            .expect("latest frame must survive bounded preview overflow");
        assert_eq!(frame.sequence, 1024);
        assert_eq!(frame.pixels, [1, 2]);
        assert_eq!(done.output_bytes, 0);
    }
    #[test]
    fn completion_on_unexpected_exit_preserves_status_and_stderr() {
        let s = Supervisor::new();
        let script = "import sys; print('fixture stream disconnected', file=sys.stderr, flush=True); sys.exit(7)";
        s.start(Launch {
            program: crate::backend_paths::python(),
            args: vec!["-c".into(), script.into()],
            output: PathBuf::new(),
            telemetry: false,
        })
        .unwrap();
        let result = wait(&s, Phase::Error);
        assert!(result.message.contains("exit status: 7"));
        assert!(result.stderr.contains("fixture stream disconnected"));
    }
    #[test]
    fn recording_start_and_stop_are_independent_of_preview_and_session() {
        let dir =
            std::env::temp_dir().join(format!("gpui-independent-record-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let out = dir.join("independent.mcap");
        let s = Supervisor::new();
        s.start(launch(
            &[worker().to_str().unwrap(), "synthetic", "--duration", "30"],
            PathBuf::new(),
        ))
        .unwrap();
        wait_frame(&s);
        s.command(
            UiCommand::StartRecording,
            out.to_string_lossy().into_owned(),
            50,
        )
        .unwrap();
        let recording_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let current = s.snapshot();
            if current.diagnostics.as_ref().and_then(|d| d.recording.phase)
                == Some(capture_protocol::wire::RecordingPhase::Recording)
            {
                break;
            }
            assert!(
                Instant::now() < recording_deadline,
                "recording did not start"
            );
            thread::sleep(Duration::from_millis(20));
        }
        thread::sleep(Duration::from_millis(200));
        s.command(UiCommand::StopRecording, String::new(), 50)
            .unwrap();
        let finalized_deadline = Instant::now() + Duration::from_secs(5);
        let recording = loop {
            let current = s.snapshot();
            if let Some(recording) = current.diagnostics.as_ref().map(|d| &d.recording)
                && recording.finalized
            {
                assert_eq!(current.phase, Phase::Running);
                assert!(current.frame.is_some());
                break recording.clone();
            }
            assert!(
                Instant::now() < finalized_deadline,
                "recording did not finalize"
            );
            thread::sleep(Duration::from_millis(20));
        };
        assert!(recording.events_written.unwrap() > 0);
        assert_eq!(decoded_event_count(&out), recording.events_written.unwrap());
        assert_eq!(
            fs::metadata(&out).unwrap().len(),
            recording.bytes_written.unwrap()
        );
        assert!(recording.finalized);
        s.stop();
        assert_eq!(wait(&s, Phase::Completed).phase, Phase::Completed);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn recording_failure_keeps_preview_running_until_source_exit() {
        let dir = std::env::temp_dir().join(format!("gpui-record-failure-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let recording_directory = dir.join("active");
        let relocated_directory = dir.join("relocated");
        let output = recording_directory.join("failed.mcap");
        fs::create_dir_all(&recording_directory).unwrap();
        let supervisor = Supervisor::new();
        let subscription = supervisor.subscribe();
        supervisor
            .start(launch(
                &[worker().to_str().unwrap(), "synthetic"],
                PathBuf::new(),
            ))
            .unwrap();
        wait_for_synthetic_ready(&supervisor, &subscription);
        wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(5),
            |snapshot| snapshot.phase == Phase::Running && snapshot.frame.is_some(),
            "synthetic source did not publish its initial frame",
        );
        supervisor
            .command(
                UiCommand::StartRecording,
                output.to_string_lossy().into_owned(),
                50,
            )
            .unwrap();
        wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(5),
            |snapshot| {
                snapshot.diagnostics.as_ref().is_some_and(|diagnostics| {
                    diagnostics.recording.phase
                        == Some(capture_protocol::wire::RecordingPhase::Recording)
                })
            },
            "worker did not acknowledge recording start",
        );
        let recording_deadline = Instant::now() + Duration::from_secs(8);
        let mut previous_events = supervisor.snapshot().total_events;
        let recording_started = loop {
            supervisor
                .command(UiCommand::ResumePreview, String::new(), 50)
                .unwrap();
            let progressed = wait_for_event(
                &supervisor,
                &subscription,
                recording_deadline,
                |snapshot| snapshot.total_events > previous_events,
                "synthetic worker did not release another event batch",
            );
            previous_events = progressed.total_events;
            if let Some(recording) = progressed
                .diagnostics
                .as_ref()
                .map(|diagnostics| &diagnostics.recording)
                .filter(|recording| recording.events_written.unwrap_or(0) > 0)
            {
                break recording.clone();
            }
        };
        assert!(recording_started.events_written.unwrap_or(0) > 0);
        fs::rename(&recording_directory, &relocated_directory).unwrap();
        std::os::unix::fs::symlink(dir.join("missing"), &recording_directory).unwrap();
        let relocated_output = relocated_directory.join("failed.mcap");
        assert!(relocated_output.is_file());
        supervisor
            .command(UiCommand::StopRecording, String::new(), 50)
            .unwrap();
        let failed_snapshot = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(5),
            |snapshot| {
                snapshot.diagnostics.as_ref().is_some_and(|diagnostics| {
                    let recording = &diagnostics.recording;
                    recording.phase == Some(capture_protocol::wire::RecordingPhase::Failed)
                        && !recording.finalized
                        && recording.events_written.unwrap_or(0) > 0
                        && recording
                            .error
                            .as_deref()
                            .is_some_and(|error| error.contains("No such file or directory"))
                })
            },
            "worker did not report the real directory-finalization failure",
        );
        let failed = failed_snapshot
            .diagnostics
            .as_ref()
            .unwrap()
            .recording
            .clone();
        let failure_frame_sequence = failed_snapshot
            .frame
            .as_ref()
            .map(|frame| frame.sequence)
            .unwrap_or(0);
        supervisor
            .command(UiCommand::ResumePreview, String::new(), 50)
            .unwrap();
        let preview_progress = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(5),
            |snapshot| {
                snapshot
                    .frame
                    .as_ref()
                    .is_some_and(|frame| frame.sequence > failure_frame_sequence)
            },
            "preview did not advance on a post-failure source batch",
        );
        supervisor.stop();
        let terminal = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(7),
            |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
            "worker did not exit after source shutdown",
        );
        assert_eq!(terminal.phase, Phase::Error);
        let diagnostic = terminal
            .session_errors
            .iter()
            .find(|diagnostic| diagnostic.category == "recording")
            .expect("recording failure must survive preview updates and shutdown");
        assert_eq!(
            diagnostic.severity(),
            crate::session_diagnostics::DiagnosticSeverity::DataIntegrity
        );
        assert!(
            diagnostic.detail.contains("No such file or directory"),
            "{}",
            diagnostic.detail
        );
        assert!(preview_progress.frame.is_some());
        assert_eq!(
            decoded_event_count(&relocated_output),
            failed.events_written.unwrap()
        );
        assert_eq!(
            fs::metadata(&relocated_output).unwrap().len(),
            failed.bytes_written.unwrap()
        );
        assert!(failed.triggers_written.is_some());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn synthetic_rate_is_published() {
        let dir = std::env::temp_dir().join(format!("gpui-rate-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let out = dir.join("rate.mcap");
        let s = Supervisor::new();
        let subscription = s.subscribe();
        s.start(launch(
            &[
                worker().to_str().unwrap(),
                "synthetic",
                "--output",
                out.to_str().unwrap(),
            ],
            out.clone(),
        ))
        .unwrap();
        wait_for_synthetic_ready(&s, &subscription);
        let current = wait_for_event(
            &s,
            &subscription,
            Instant::now() + Duration::from_secs(5),
            |snapshot| {
                snapshot.total_events > 0 && snapshot.event_rate.is_some_and(|rate| rate > 0.0)
            },
            "no positive rate was published after genuine synthetic events",
        );
        assert!(current.total_events > 0);
        assert!(current.event_rate.is_some_and(|rate| rate > 0.0));
        s.stop();
        wait_for_event(
            &s,
            &subscription,
            Instant::now() + Duration::from_secs(7),
            |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
            "synthetic rate worker did not terminate",
        );
        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn forced_timeout_kills_and_reaps() {
        let dir = std::env::temp_dir().join(format!("gpui-timeout-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let out = dir.join("timeout.mcap");
        let encoded = frame_message(1, &[1, 2]);
        let hex = encoded
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let script = format!(
            "import sys,signal,os; signal.signal(signal.SIGINT, signal.SIG_IGN); print('fixture pid='+str(os.getpid()), file=sys.stderr, flush=True); sys.stdout.buffer.write(bytes.fromhex('{hex}')); sys.stdout.flush(); sys.stdin.buffer.read(1)"
        );
        let s = Supervisor::new();
        let subscription = s.subscribe();
        s.start(Launch {
            program: crate::backend_paths::python(),
            args: vec!["-c".into(), script],
            output: out,
            telemetry: false,
        })
        .unwrap();
        let ready = wait_for_event(
            &s,
            &subscription,
            Instant::now() + Duration::from_secs(5),
            |snapshot| snapshot.frame.is_some() && snapshot.stderr.contains("fixture pid="),
            "live pipe fixture did not acknowledge readiness",
        );
        let pid = ready
            .stderr
            .lines()
            .find_map(|line| line.strip_prefix("fixture pid="))
            .expect("fixture PID was drained from stderr")
            .to_owned();
        let alive = Command::new("/bin/kill")
            .args(["-0", &pid])
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(alive.success(), "pipe fixture {pid} exited before Stop");
        s.stop();
        let terminal = wait_for_event(
            &s,
            &subscription,
            Instant::now() + Duration::from_secs(7),
            |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
            "supervisor did not finish the forced-stop path",
        );
        assert_eq!(terminal.phase, Phase::Error);
        assert!(
            terminal
                .message
                .contains("process group killed and child reaped"),
            "{}",
            terminal.message
        );
        let alive = Command::new("/bin/kill")
            .args(["-0", &pid])
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(
            !alive.success(),
            "timed-out fixture PID {pid} is still alive"
        );
    }

    #[test]
    fn malformed_and_truncated_binary_messages_are_protocol_errors() {
        let valid = frame_message(1, &[1, 2]);
        let mut malformed = valid.clone();
        malformed[8..12].copy_from_slice(b"NOPE");
        let mut truncated = valid;
        truncated.pop();
        for (name, encoded) in [("bad-identifier", malformed), ("short-payload", truncated)] {
            let s = Supervisor::new();
            s.start(Launch {
                program: crate::backend_paths::python(),
                args: child_for_bytes(&encoded, "sys.exit(0)"),
                output: PathBuf::new(),
                telemetry: true,
            })
            .unwrap();
            let result = wait(&s, Phase::Error);
            assert!(
                result.message.contains("stdout protocol error"),
                "{name}: {}",
                result.message
            );
        }
    }

    #[test]
    fn synthetic_stop_captures_final_count_and_flushed_bytes() {
        let dir = std::env::temp_dir().join(format!("gpui-final-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let out = dir.join("final.mcap");
        let s = Supervisor::new();
        let subscription = s.subscribe();
        s.start(launch(
            &[
                worker().to_str().unwrap(),
                "synthetic",
                "--output",
                out.to_str().unwrap(),
                "--duration",
                "30",
            ],
            out.clone(),
        ))
        .unwrap();
        wait_for_synthetic_ready(&s, &subscription);
        wait_for_event(
            &s,
            &subscription,
            Instant::now() + Duration::from_secs(5),
            |snapshot| snapshot.frame.is_some(),
            "ready synthetic worker did not publish a binary frame",
        );
        s.stop();
        let done = wait_for_event(
            &s,
            &subscription,
            Instant::now() + Duration::from_secs(8),
            |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
            "synthetic worker did not finalize and stop",
        );
        assert_eq!(done.phase, Phase::Completed, "{done:?}");
        assert_eq!(decoded_event_count(&out), done.total_events);
        assert_eq!(done.output_bytes, fs::metadata(&out).unwrap().len());
        let _ = fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod camera_configuration_supervisor_tests {
    use super::*;
    use capture_protocol::{
        configuration::{self, ConfigurationState, DeviceSensorConfiguration, RecordingState},
        wire::{ApplyStatus, ReadbackMode, RecordingPhase, ValueOrigin},
    };
    use std::io::Write;

    fn initial_state(generation: u64, phase: RecordingPhase) -> ConfigurationState {
        ConfigurationState {
            session_generation: generation,
            request_id: 1,
            requested: DeviceSensorConfiguration::default(),
            current: None,
            current_origin: ValueOrigin::Unknown,
            applied: None,
            applied_origin: ValueOrigin::Unknown,
            apply_status: ApplyStatus::NotRequested,
            readback_mode: ReadbackMode::Unavailable,
            acknowledged_request_id: 0,
            transport: configuration::TransportOptions::default(),
            visualization: configuration::VisualizationSettings::default(),
            recording: RecordingState {
                phase,
                output_path: None,
                session_generation: generation,
                sensor_configuration_policy:
                    capture_protocol::wire::SensorConfigurationPolicy::FreezeDuringRecording,
            },
            error: None,
        }
    }

    fn diagnostics_with_recording_phase(phase: Option<RecordingPhase>) -> Diagnostics {
        Diagnostics {
            acquisition: capture_protocol::AcquisitionDiagnostics {
                sensor_clock_us: None,
                total_events: None,
                positive_events: None,
                negative_events: None,
                total_rate_hz: None,
                positive_rate_hz: None,
                negative_rate_hz: None,
                backlog: None,
                dropped_packets: None,
                dropped_packets_available: false,
                delivery_latency_ms: None,
                driver_status_available: false,
            },
            recording: capture_protocol::RecordingDiagnostics {
                phase,
                path: None,
                bytes_written: None,
                events_written: None,
                triggers_written: None,
                queue_bytes: None,
                finalized: false,
                error: None,
            },
            preview: capture_protocol::PreviewDiagnostics {
                sequence: None,
                fps: None,
                accumulation_ms: None,
                paused: false,
                skipped_batches: None,
                processing_ms: None,
            },
            visualization: capture_protocol::VisualizationDiagnostics {
                phase: None,
                sampled_events: None,
                skipped_batches: None,
                queue_bytes: None,
                error: None,
            },
        }
    }

    #[test]
    fn supervisor_api_emits_typed_mask_and_absent_rate_limiter_request() {
        let supervisor = Supervisor::new();
        let state = initial_state(73, RecordingPhase::Idle);
        let capabilities = configuration::evk4_device_capabilities("fixture", None).unwrap();
        let (sender, receiver) = mpsc::sync_channel(8);
        *supervisor.control.lock().unwrap() = Some(sender);
        *supervisor.inner.lock().unwrap() = Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Camera),
            camera_ready: true,
            configuration_state: Some(state.clone()),
            device_capabilities: Some(capabilities),
            diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
            ..Snapshot::default()
        };
        let mut draft = state.clone();
        draft.requested.pixel_mask[0] = 1;
        draft.requested.rate_limiter = None;
        supervisor.submit_configuration_state(draft).unwrap();
        let Control::Configuration(packet, generation, request_id) = receiver.try_recv().unwrap()
        else {
            panic!("production supervisor did not enqueue a configuration envelope");
        };
        assert_eq!((generation, request_id), (73, 2));
        let decoded =
            configuration::decode_configuration_state(&packet, Some(73), Some(1), None).unwrap();
        assert_eq!(decoded.requested.pixel_mask[0], 1);
        assert_eq!(decoded.requested.rate_limiter, None);
        assert_eq!(decoded.current, None);
        assert_eq!(decoded.applied, None);
        assert_eq!(
            supervisor.snapshot().pending_configuration_request,
            Some((73, 2))
        );
    }

    #[test]
    fn display_request_encodes_acknowledged_camera_shadow_not_caller_fields() {
        let supervisor = Supervisor::new();
        let mut acknowledged_state = initial_state(77, RecordingPhase::Idle);
        let acknowledged = DeviceSensorConfiguration::default();
        acknowledged_state.current = Some(acknowledged.clone());
        acknowledged_state.current_origin = ValueOrigin::ApplicationShadow;
        acknowledged_state.applied = Some(acknowledged.clone());
        acknowledged_state.applied_origin = ValueOrigin::ApplicationShadow;
        acknowledged_state.apply_status = ApplyStatus::AppliedUnverified;
        acknowledged_state.readback_mode = ReadbackMode::ApplicationShadow;
        acknowledged_state.acknowledged_request_id = acknowledged_state.request_id;
        let (sender, receiver) = mpsc::sync_channel(8);
        *supervisor.control.lock().unwrap() = Some(sender);
        *supervisor.inner.lock().unwrap() = Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Camera),
            camera_ready: true,
            configuration_state: Some(acknowledged_state.clone()),
            ..Snapshot::default()
        };
        let mut request = acknowledged_state;
        request.visualization.display_mode = capture_protocol::wire::DisplayMode::Automatic;
        request.visualization.display_preset = capture_protocol::wire::DisplayPreset::Detail;
        request.visualization.accumulation_ms = 25;
        let mut forged_current = acknowledged.clone();
        forged_current.biases.pr = 901;
        let mut forged_applied = acknowledged.clone();
        forged_applied.biases.fo = -902;
        request.current = Some(forged_current);
        request.current_origin = ValueOrigin::DriverDefault;
        request.applied = Some(forged_applied);
        request.applied_origin = ValueOrigin::ApplicationRequest;
        request.readback_mode = ReadbackMode::Unavailable;
        supervisor.submit_configuration_state(request).unwrap();
        let Control::Configuration(packet, generation, request_id) = receiver.try_recv().unwrap()
        else {
            panic!("production supervisor did not enqueue the display request");
        };
        assert_eq!((generation, request_id), (77, 2));
        let decoded =
            configuration::decode_configuration_state(&packet, Some(77), Some(1), None).unwrap();
        assert_eq!(decoded.current, Some(acknowledged.clone()));
        assert_eq!(decoded.current_origin, ValueOrigin::ApplicationShadow);
        assert_eq!(decoded.applied, Some(acknowledged));
        assert_eq!(decoded.applied_origin, ValueOrigin::ApplicationShadow);
        assert_eq!(decoded.readback_mode, ReadbackMode::ApplicationShadow);
        assert_eq!(decoded.acknowledged_request_id, 0);
        assert_eq!(decoded.apply_status, ApplyStatus::Pending);
        assert_eq!(
            decoded.visualization.display_mode,
            capture_protocol::wire::DisplayMode::Automatic
        );
        assert_eq!(
            decoded.visualization.display_preset,
            capture_protocol::wire::DisplayPreset::Detail
        );

        let mut validator = Command::new(crate::backend_paths::python())
            .args([
                "-I",
                "-B",
                "-c",
                "import sys; sys.path.insert(0, sys.argv[1]); from test_display_runtime import validate_supervisor_display_packet; validate_supervisor_display_packet(sys.stdin.buffer.read())",
            ])
            .arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        validator.stdin.take().unwrap().write_all(&packet).unwrap();
        let validation = validator.wait_with_output().unwrap();
        assert!(
            validation.status.success(),
            "Python worker display validation failed: {}",
            String::from_utf8_lossy(&validation.stderr)
        );
    }

    #[test]
    fn supervisor_rejects_configuration_for_non_camera_source_without_enqueue() {
        let supervisor = Supervisor::new();
        let state = initial_state(74, RecordingPhase::Idle);
        let (sender, receiver) = mpsc::sync_channel(8);
        *supervisor.control.lock().unwrap() = Some(sender);
        *supervisor.inner.lock().unwrap() = Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Synthetic),
            camera_ready: false,
            configuration_state: Some(state.clone()),
            ..Snapshot::default()
        };
        let mut request = state;
        request.requested.enable_output = false;
        assert!(
            supervisor
                .submit_configuration_state(request)
                .unwrap_err()
                .contains("physical camera controls require a ready, active camera")
        );
        assert!(receiver.try_recv().is_err());
        assert_eq!(supervisor.snapshot().pending_configuration_request, None);
    }

    #[test]
    fn supervisor_explicit_reopen_route_accepts_valid_open_time_draft_only() {
        let supervisor = Supervisor::new();
        let state = initial_state(78, RecordingPhase::Idle);
        let (sender, receiver) = mpsc::sync_channel(8);
        *supervisor.control.lock().unwrap() = Some(sender);
        *supervisor.inner.lock().unwrap() = Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Camera),
            camera_ready: true,
            diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
            device_capabilities: Some(
                configuration::evk4_device_capabilities("0.17.0", None).unwrap(),
            ),
            configuration_state: Some(state.clone()),
            ..Snapshot::default()
        };

        let mut draft = state;
        draft.requested.clock = capture_protocol::wire::ClockValue::External;
        draft.requested.enable_external_trigger = false;
        draft.requested.rate_limiter = Some(configuration::RateLimiter {
            reference_period_us: 31,
            maximum_events_per_period: 4_000_000,
        });

        assert!(
            supervisor
                .submit_configuration_state(draft.clone())
                .is_err()
        );
        assert!(receiver.try_recv().is_err());
        supervisor.submit_camera_reopen_state(draft).unwrap();
        let Control::Configuration(packet, generation, request_id) = receiver.try_recv().unwrap()
        else {
            panic!("production supervisor did not enqueue the reopen request");
        };
        assert_eq!((generation, request_id), (78, 2));
        let decoded =
            configuration::decode_configuration_state(&packet, Some(78), Some(1), None).unwrap();
        assert_eq!(
            decoded.requested.clock,
            capture_protocol::wire::ClockValue::External
        );
        assert!(!decoded.requested.enable_external_trigger);
        assert_eq!(
            decoded.requested.rate_limiter,
            Some(configuration::RateLimiter {
                reference_period_us: 31,
                maximum_events_per_period: 4_000_000,
            })
        );
    }

    #[test]
    fn supervisor_admits_only_native_threshold_wire_representation_through_the_live_queue() {
        let supervisor = Supervisor::new();
        let state = initial_state(81, RecordingPhase::Idle);
        let (sender, receiver) = mpsc::sync_channel(8);
        *supervisor.control.lock().unwrap() = Some(sender);
        let python_capabilities = configuration::evk4_device_capabilities("0.18.2", None).unwrap();
        let python_threshold = python_capabilities
            .attributes
            .iter()
            .find(|attribute| attribute.id == capture_protocol::wire::AttributeId::BiasDiffOn)
            .unwrap();
        assert_eq!(
            python_capabilities.model,
            capture_protocol::wire::DeviceModel::PropheseeEvk4
        );
        assert_eq!(python_capabilities.driver_name, "neuromorphic_drivers");
        assert_eq!(python_capabilities.driver_version, "0.18.2");
        assert_eq!(
            python_threshold.bounds.knowledge,
            capture_protocol::wire::ConstraintKnowledge::Unknown
        );
        assert_eq!(
            python_threshold.bounds.provenance,
            capture_protocol::wire::ConstraintProvenance::Unknown
        );
        assert!(python_threshold.bounds.minimum.is_none());
        assert!(python_threshold.bounds.maximum.is_none());
        *supervisor.inner.lock().unwrap() = Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Camera),
            camera_ready: true,
            diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
            device_capabilities: Some(python_capabilities),
            configuration_state: Some(state.clone()),
            ..Snapshot::default()
        };
        let mut requested = state.clone();
        requested.requested.biases.diff_on = 1;
        let error = supervisor
            .submit_configuration_state(requested)
            .unwrap_err();
        assert!(
            error.contains("device-reported safe bounds are unavailable for BiasDiffOn"),
            "{error}"
        );
        assert!(receiver.try_recv().is_err());

        let native_capabilities = configuration::evk4_device_capabilities("0.17.0", None).unwrap();
        let native_threshold = native_capabilities
            .attributes
            .iter()
            .find(|attribute| attribute.id == capture_protocol::wire::AttributeId::BiasDiffOff)
            .unwrap();
        assert_eq!(
            native_capabilities.model,
            capture_protocol::wire::DeviceModel::PropheseeEvk4
        );
        assert_eq!(native_capabilities.driver_name, "neuromorphic_drivers");
        assert_eq!(native_capabilities.driver_version, "0.17.0");
        assert_eq!(
            native_threshold.bounds.provenance,
            capture_protocol::wire::ConstraintProvenance::WireType
        );
        assert_eq!(
            native_threshold.bounds.minimum,
            Some(configuration::CapabilityValue::Int16(0))
        );
        assert_eq!(
            native_threshold.bounds.maximum,
            Some(configuration::CapabilityValue::Int16(i16::from(u8::MAX)))
        );
        *supervisor.inner.lock().unwrap() = Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Camera),
            camera_ready: true,
            diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
            device_capabilities: Some(native_capabilities),
            configuration_state: Some(state.clone()),
            ..Snapshot::default()
        };
        let mut requested = state.clone();
        requested.requested.biases.diff_off = i16::from(u8::MAX);
        supervisor
            .submit_configuration_state(requested.clone())
            .unwrap();
        let Control::Configuration(packet, generation, request_id) = receiver.try_recv().unwrap()
        else {
            panic!("production supervisor did not enqueue a live threshold request");
        };
        assert_eq!((generation, request_id), (81, 2));
        let decoded =
            configuration::decode_configuration_state(&packet, Some(81), Some(1), None).unwrap();
        assert_eq!(decoded.requested.biases.diff_on, 0);
        assert_eq!(decoded.requested.biases.diff_off, i16::from(u8::MAX));
        assert_eq!(decoded.apply_status, ApplyStatus::Pending);
        assert_eq!(decoded.applied, state.applied);
        assert_eq!(decoded.readback_mode, ReadbackMode::Unavailable);
    }

    #[test]
    fn supervisor_rejects_reopen_during_recording_and_stale_generation() {
        let supervisor = Supervisor::new();
        let state = initial_state(78, RecordingPhase::Recording);
        let (sender, receiver) = mpsc::sync_channel(8);
        *supervisor.control.lock().unwrap() = Some(sender);
        *supervisor.inner.lock().unwrap() = Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Camera),
            camera_ready: true,
            diagnostics: Some(diagnostics_with_recording_phase(Some(
                RecordingPhase::Recording,
            ))),
            device_capabilities: Some(
                configuration::evk4_device_capabilities("0.17.0", None).unwrap(),
            ),
            configuration_state: Some(state.clone()),
            ..Snapshot::default()
        };
        let mut draft = state;
        draft.requested.clock = capture_protocol::wire::ClockValue::External;
        assert!(
            supervisor
                .submit_camera_reopen_state(draft.clone())
                .is_err()
        );
        assert!(receiver.try_recv().is_err());

        let mut stale = draft;
        stale.session_generation = 77;
        assert!(supervisor.submit_camera_reopen_state(stale).is_err());
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn supervisor_accepts_only_matching_fresh_generation_after_reopen() {
        let requested = DeviceSensorConfiguration {
            clock: capture_protocol::wire::ClockValue::External,
            enable_external_trigger: false,
            rate_limiter: Some(configuration::RateLimiter {
                reference_period_us: 31,
                maximum_events_per_period: 4_000_000,
            }),
            ..DeviceSensorConfiguration::default()
        };
        let mut pending = initial_state(78, RecordingPhase::Idle);
        pending.request_id = 3;
        pending.acknowledged_request_id = 2;
        pending.requested = requested.clone();
        pending.apply_status = ApplyStatus::Pending;
        let mut snapshot = Snapshot {
            configuration_state: Some(pending),
            pending_configuration_request: Some((78, 3)),
            pending_camera_reopen: true,
            session_errors: vec![SessionDiagnostic::from_worker(
                "camera_unavailable",
                "previous camera generation failed",
            )],
            stderr: "previous generation log".into(),
            ..Snapshot::default()
        };
        let mut reopened = initial_state(79, RecordingPhase::Idle);
        reopened.requested = requested.clone();
        reopened.current = Some(requested.clone());
        reopened.current_origin = ValueOrigin::ApplicationShadow;
        reopened.applied = Some(requested.clone());
        reopened.applied_origin = ValueOrigin::ApplicationShadow;
        reopened.apply_status = ApplyStatus::AppliedUnverified;
        reopened.request_id = 1;
        reopened.acknowledged_request_id = 1;

        let mut stale_acknowledgement = reopened.clone();
        stale_acknowledgement.acknowledged_request_id = 2;
        assert!(accept_configuration_state(&mut snapshot, stale_acknowledgement).is_err());
        assert_eq!(snapshot.pending_configuration_request, Some((78, 3)));
        assert!(snapshot.pending_camera_reopen);

        accept_configuration_state(&mut snapshot, reopened.clone()).unwrap();

        assert_eq!(snapshot.configuration_state, Some(reopened));
        assert_eq!(snapshot.pending_configuration_request, None);
        assert!(!snapshot.pending_camera_reopen);
        assert_eq!(snapshot.acknowledged_configuration, Some(requested));
        assert!(snapshot.session_errors.is_empty());
        assert!(snapshot.stderr.is_empty());
    }

    #[test]
    fn supervisor_retries_failed_sensor_requests_against_the_acknowledged_configuration() {
        for apply_status in [ApplyStatus::Rejected, ApplyStatus::Failed] {
            let acknowledged = DeviceSensorConfiguration::default();
            let mut failed = initial_state(82, RecordingPhase::Idle);
            failed.request_id = 2;
            failed.acknowledged_request_id = 1;
            failed.requested.enable_output = false;
            failed.current = Some(acknowledged.clone());
            failed.current_origin = ValueOrigin::ApplicationShadow;
            failed.applied = Some(acknowledged.clone());
            failed.applied_origin = ValueOrigin::ApplicationShadow;
            failed.apply_status = apply_status;
            failed.error = Some(format!("{apply_status:?} from the backend"));
            let capabilities = configuration::evk4_device_capabilities("0.17.0", None).unwrap();

            let locked = Supervisor::new();
            let (locked_sender, locked_receiver) = mpsc::sync_channel(8);
            *locked.control.lock().unwrap() = Some(locked_sender);
            *locked.inner.lock().unwrap() = Snapshot {
                phase: Phase::Running,
                source: Some(capture_protocol::Source::Camera),
                camera_ready: true,
                diagnostics: Some(diagnostics_with_recording_phase(Some(
                    RecordingPhase::Recording,
                ))),
                device_capabilities: Some(capabilities.clone()),
                configuration_state: Some(failed.clone()),
                acknowledged_configuration: Some(acknowledged.clone()),
                ..Snapshot::default()
            };
            let error = locked
                .submit_configuration_state(failed.clone())
                .unwrap_err();
            assert!(error.contains("locked during recording"), "{error}");
            assert!(locked_receiver.try_recv().is_err());
            assert_eq!(locked.snapshot().pending_configuration_request, None);

            let supervisor = Supervisor::new();
            let (sender, receiver) = mpsc::sync_channel(8);
            *supervisor.control.lock().unwrap() = Some(sender);
            *supervisor.inner.lock().unwrap() = Snapshot {
                phase: Phase::Running,
                source: Some(capture_protocol::Source::Camera),
                camera_ready: true,
                diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
                device_capabilities: Some(capabilities),
                configuration_state: Some(failed.clone()),
                acknowledged_configuration: Some(acknowledged.clone()),
                ..Snapshot::default()
            };

            supervisor
                .submit_configuration_state(failed.clone())
                .unwrap();
            let Control::Configuration(packet, generation, request_id) =
                receiver.try_recv().unwrap()
            else {
                panic!("matching failed request was not re-enqueued by the production supervisor");
            };
            assert_eq!((generation, request_id), (82, 3));
            let decoded =
                configuration::decode_configuration_state(&packet, Some(82), Some(2), None)
                    .unwrap();
            assert_eq!(decoded.requested, failed.requested);
            assert_eq!(decoded.apply_status, ApplyStatus::Pending);
            assert_eq!(decoded.acknowledged_request_id, 0);
            assert_eq!(decoded.current, Some(acknowledged.clone()));
            assert_eq!(decoded.applied, Some(acknowledged.clone()));

            let accepted = supervisor.snapshot();
            assert_eq!(accepted.pending_configuration_request, Some((82, 3)));
            assert_eq!(
                accepted.acknowledged_configuration,
                Some(acknowledged.clone())
            );
            assert_eq!(
                accepted
                    .configuration_state
                    .as_ref()
                    .unwrap()
                    .acknowledged_request_id,
                1
            );
            assert_eq!(
                accepted.configuration_state.as_ref().unwrap().applied,
                Some(acknowledged.clone())
            );
        }
    }

    #[test]
    fn supervisor_does_not_accept_unrequested_or_mismatched_new_generation() {
        let mut pending = initial_state(78, RecordingPhase::Idle);
        pending.request_id = 2;
        pending.requested.clock = capture_protocol::wire::ClockValue::External;
        pending.apply_status = ApplyStatus::Pending;
        let mut snapshot = Snapshot {
            configuration_state: Some(pending),
            pending_configuration_request: Some((78, 2)),
            pending_camera_reopen: true,
            ..Snapshot::default()
        };
        let mut unexpected = initial_state(79, RecordingPhase::Idle);
        unexpected.current = Some(DeviceSensorConfiguration::default());
        unexpected.current_origin = ValueOrigin::ApplicationShadow;
        unexpected.applied = Some(DeviceSensorConfiguration::default());
        unexpected.applied_origin = ValueOrigin::ApplicationShadow;
        unexpected.apply_status = ApplyStatus::AppliedUnverified;
        unexpected.acknowledged_request_id = 1;

        assert!(accept_configuration_state(&mut snapshot, unexpected).is_err());
        assert_eq!(snapshot.pending_configuration_request, Some((78, 2)));
        assert!(snapshot.pending_camera_reopen);
    }

    #[test]
    fn supervisor_admits_display_only_request_during_synthetic_recording() {
        let supervisor = Supervisor::new();
        let state = initial_state(78, RecordingPhase::Recording);
        let (sender, receiver) = mpsc::sync_channel(8);
        *supervisor.control.lock().unwrap() = Some(sender);
        *supervisor.inner.lock().unwrap() = Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Synthetic),
            camera_ready: false,
            configuration_state: Some(state.clone()),
            ..Snapshot::default()
        };
        let mut request = state;
        request.visualization.display_mode = capture_protocol::wire::DisplayMode::Automatic;
        request.visualization.display_preset = capture_protocol::wire::DisplayPreset::Context;
        supervisor.submit_configuration_state(request).unwrap();
        let Control::Configuration(packet, generation, request_id) = receiver.try_recv().unwrap()
        else {
            panic!("production supervisor did not enqueue synthetic display settings");
        };
        assert_eq!((generation, request_id), (78, 2));
        let decoded =
            configuration::decode_configuration_state(&packet, Some(78), Some(1), None).unwrap();
        assert_eq!(decoded.requested, DeviceSensorConfiguration::default());
        assert_eq!(decoded.recording.phase, RecordingPhase::Recording);
        assert_eq!(
            decoded.visualization.display_mode,
            capture_protocol::wire::DisplayMode::Automatic
        );
        assert_eq!(
            decoded.visualization.display_preset,
            capture_protocol::wire::DisplayPreset::Context
        );
        assert_eq!(
            supervisor.snapshot().pending_configuration_request,
            Some((78, 2))
        );
    }

    #[test]
    fn unknown_reported_bias_bounds_reject_only_changed_biases() {
        let before = DeviceSensorConfiguration::default();
        let mut after = before.clone();
        after.x_mask[0] = 1;
        let unknown = configuration::evk4_device_capabilities("fixture", None).unwrap();
        assert!(validate_live_sensor_changes(&before, &after, Some(&unknown)).is_ok());
        after.biases.fo = 1;
        assert!(
            validate_live_sensor_changes(&before, &after, Some(&unknown))
                .unwrap_err()
                .contains("bounds are unavailable")
        );
        let mut bounds = std::collections::BTreeMap::new();
        bounds.insert("fo", (0, 2));
        let known = configuration::evk4_device_capabilities("fixture", Some(&bounds)).unwrap();
        assert!(validate_live_sensor_changes(&before, &after, Some(&known)).is_ok());
        after.biases.fo = 3;
        assert!(validate_live_sensor_changes(&before, &after, Some(&known)).is_err());
    }

    #[test]
    fn live_recording_diagnostics_override_idle_embedded_recording_phase() {
        let mut snapshot = Snapshot::default();
        snapshot.configuration_state = Some(initial_state(73, RecordingPhase::Idle));
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            RecordingPhase::Recording,
        )));
        assert!(recording_locked(&snapshot));
    }

    #[test]
    fn recording_lock_fails_closed_without_diagnostics_or_known_recording_phase() {
        let mut snapshot = Snapshot::default();
        snapshot.configuration_state = Some(initial_state(73, RecordingPhase::Idle));
        assert!(recording_locked(&snapshot));
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(None));
        assert!(recording_locked(&snapshot));
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle)));
        assert!(!recording_locked(&snapshot));
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            RecordingPhase::Completed,
        )));
        assert!(!recording_locked(&snapshot));
    }

    #[test]
    fn driver_call_returned_releases_lifecycle_without_advancing_acknowledged_shadow() {
        let mut snapshot = Snapshot::default();
        snapshot.configuration_state = Some(initial_state(73, RecordingPhase::Idle));
        let mut latest = initial_state(73, RecordingPhase::Idle);
        latest.request_id = 2;
        latest.apply_status = ApplyStatus::Pending;
        snapshot.configuration_state = Some(latest);
        snapshot.pending_configuration_request = Some((73, 2));
        let stale = initial_state(73, RecordingPhase::Idle);
        assert!(accept_configuration_state(&mut snapshot, stale).is_err());
        assert_eq!(snapshot.pending_configuration_request, Some((73, 2)));
        assert_eq!(snapshot.configuration_state.as_ref().unwrap().request_id, 2);
    }
}
