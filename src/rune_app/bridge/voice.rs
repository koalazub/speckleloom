use std::collections::VecDeque;
use std::fmt::{Display, Formatter};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
#[cfg(test)]
use std::time::{Duration, Instant};

#[cfg(test)]
use super::wake::wait_timeout_unpoisoned;
use super::wake::{WakeNotify, lock_unpoisoned};
use crate::voice_commands::{
    self, VoiceIntent, VoiceListenerContext as DictationContext,
    VoiceListenerStatus as DictationStatus, VoiceWake, VoiceWindowGate,
};

pub const MAX_VOICE_TRANSCRIPTS: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceListenerPhase {
    Stopped,
    Starting,
    Listening,
    Paused,
    Stopping,
    Failed,
}

impl VoiceListenerPhase {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Starting => "starting",
            Self::Listening => "listening",
            Self::Paused => "paused",
            Self::Stopping => "stopping",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VoiceListenerStatus {
    Stopped,
    Starting,
    Listening,
    Paused,
    Stopping,
    Failed(String),
}

impl VoiceListenerStatus {
    pub fn message(&self) -> &str {
        match self {
            Self::Stopped => "Voice listening stopped.",
            Self::Starting => "Starting voice listener…",
            Self::Listening => "Listening for voice commands.",
            Self::Paused => "Voice listening paused while the window is inactive.",
            Self::Stopping => "Stopping voice listener…",
            Self::Failed(message) => message,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VoiceLifecycle {
    Stopped { next_generation: u64 },
    Starting { generation: u64 },
    Listening { generation: u64 },
    Paused { generation: u64 },
    Stopping { generation: u64 },
    Failed { generation: u64, message: String },
}

impl Default for VoiceLifecycle {
    fn default() -> Self {
        Self::Stopped { next_generation: 1 }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceListenerCore {
    lifecycle: VoiceLifecycle,
    window_active: bool,
    revision: u64,
}

impl Default for VoiceListenerCore {
    fn default() -> Self {
        Self::new()
    }
}

impl VoiceListenerCore {
    pub fn new() -> Self {
        Self {
            lifecycle: VoiceLifecycle::default(),
            window_active: true,
            revision: 0,
        }
    }

    fn bump(&mut self) {
        self.revision = self.revision.wrapping_add(1).max(1);
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn lifecycle(&self) -> &VoiceLifecycle {
        &self.lifecycle
    }

    pub fn window_active(&self) -> bool {
        self.window_active
    }

    pub fn phase(&self) -> VoiceListenerPhase {
        match &self.lifecycle {
            VoiceLifecycle::Stopped { .. } => VoiceListenerPhase::Stopped,
            VoiceLifecycle::Starting { .. } => VoiceListenerPhase::Starting,
            VoiceLifecycle::Listening { .. } => VoiceListenerPhase::Listening,
            VoiceLifecycle::Paused { .. } => VoiceListenerPhase::Paused,
            VoiceLifecycle::Stopping { .. } => VoiceListenerPhase::Stopping,
            VoiceLifecycle::Failed { .. } => VoiceListenerPhase::Failed,
        }
    }

    pub fn status(&self) -> VoiceListenerStatus {
        match &self.lifecycle {
            VoiceLifecycle::Stopped { .. } => VoiceListenerStatus::Stopped,
            VoiceLifecycle::Starting { .. } => VoiceListenerStatus::Starting,
            VoiceLifecycle::Listening { .. } => VoiceListenerStatus::Listening,
            VoiceLifecycle::Paused { .. } => VoiceListenerStatus::Paused,
            VoiceLifecycle::Stopping { .. } => VoiceListenerStatus::Stopping,
            VoiceLifecycle::Failed { message, .. } => VoiceListenerStatus::Failed(message.clone()),
        }
    }

    pub fn generation(&self) -> Option<u64> {
        match &self.lifecycle {
            VoiceLifecycle::Stopped { .. } => None,
            VoiceLifecycle::Starting { generation }
            | VoiceLifecycle::Listening { generation }
            | VoiceLifecycle::Paused { generation }
            | VoiceLifecycle::Stopping { generation }
            | VoiceLifecycle::Failed { generation, .. } => Some(*generation),
        }
    }

    pub fn is_running(&self) -> bool {
        matches!(
            &self.lifecycle,
            VoiceLifecycle::Starting { .. }
                | VoiceLifecycle::Listening { .. }
                | VoiceLifecycle::Paused { .. }
        )
    }

    pub fn is_active(&self) -> bool {
        self.is_running() || matches!(&self.lifecycle, VoiceLifecycle::Stopping { .. })
    }

    pub fn start(&mut self) -> Option<u64> {
        let next_generation = match &self.lifecycle {
            VoiceLifecycle::Stopped { next_generation } => *next_generation,
            VoiceLifecycle::Failed { generation, .. } => generation.wrapping_add(1).max(1),
            _ => return None,
        };
        let generation = next_generation.max(1);
        self.lifecycle = VoiceLifecycle::Starting { generation };
        self.bump();
        Some(generation)
    }

    pub fn notice_started(&mut self, generation: u64) -> bool {
        let current = match &self.lifecycle {
            VoiceLifecycle::Starting {
                generation: current,
            } => *current,
            _ => return false,
        };
        if current != generation {
            return false;
        }
        self.lifecycle = if self.window_active {
            VoiceLifecycle::Listening { generation }
        } else {
            VoiceLifecycle::Paused { generation }
        };
        self.bump();
        true
    }

    pub fn stop(&mut self) -> Option<u64> {
        let generation = match &self.lifecycle {
            VoiceLifecycle::Starting { generation }
            | VoiceLifecycle::Listening { generation }
            | VoiceLifecycle::Paused { generation } => *generation,
            VoiceLifecycle::Stopping { generation } => return Some(*generation),
            VoiceLifecycle::Stopped { .. } | VoiceLifecycle::Failed { .. } => return None,
        };
        self.lifecycle = VoiceLifecycle::Stopping { generation };
        self.bump();
        Some(generation)
    }

    pub fn set_window_active(&mut self, active: bool) -> bool {
        if self.window_active == active {
            return false;
        }
        self.window_active = active;
        let next = match &self.lifecycle {
            VoiceLifecycle::Listening { generation } if !active => Some(VoiceLifecycle::Paused {
                generation: *generation,
            }),
            VoiceLifecycle::Paused { generation } if active => Some(VoiceLifecycle::Listening {
                generation: *generation,
            }),
            _ => None,
        };
        if let Some(next) = next {
            self.lifecycle = next;
        }
        self.bump();
        true
    }

    pub fn note_worker_stopped(&mut self, generation: u64) -> bool {
        let active_generation = match &self.lifecycle {
            VoiceLifecycle::Starting { generation }
            | VoiceLifecycle::Listening { generation }
            | VoiceLifecycle::Paused { generation }
            | VoiceLifecycle::Stopping { generation } => *generation,
            VoiceLifecycle::Stopped { .. } | VoiceLifecycle::Failed { .. } => return false,
        };
        if active_generation != generation {
            return false;
        }
        let next_generation = generation.wrapping_add(1).max(1);
        self.lifecycle = VoiceLifecycle::Stopped { next_generation };
        self.bump();
        true
    }

    pub fn note_failed(&mut self, generation: u64, message: String) -> bool {
        let active_generation = match &self.lifecycle {
            VoiceLifecycle::Starting { generation }
            | VoiceLifecycle::Listening { generation }
            | VoiceLifecycle::Paused { generation }
            | VoiceLifecycle::Stopping { generation } => *generation,
            VoiceLifecycle::Stopped { .. } | VoiceLifecycle::Failed { .. } => return false,
        };
        if active_generation != generation {
            return false;
        }
        self.lifecycle = VoiceLifecycle::Failed {
            generation,
            message,
        };
        self.bump();
        true
    }

    pub fn next_generation_after_failure(&self) -> u64 {
        match &self.lifecycle {
            VoiceLifecycle::Failed { generation, .. } => generation.wrapping_add(1).max(1),
            VoiceLifecycle::Stopped { next_generation } => *next_generation,
            VoiceLifecycle::Starting { generation }
            | VoiceLifecycle::Listening { generation }
            | VoiceLifecycle::Paused { generation }
            | VoiceLifecycle::Stopping { generation } => generation.wrapping_add(1).max(1),
        }
    }

    fn cancel_stopping_for_reopen(&mut self) -> bool {
        let generation = match &self.lifecycle {
            VoiceLifecycle::Stopping { generation } => *generation,
            _ => return false,
        };
        self.lifecycle = VoiceLifecycle::Stopped {
            next_generation: generation.wrapping_add(1).max(1),
        };
        self.bump();
        true
    }
}

#[derive(Debug)]
pub enum VoiceError {
    Closed,
    AlreadyRunning,
    NotRunning,
    QueueFull,
    Thread { source: std::io::Error },
}

impl Display for VoiceError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed => formatter.write_str("voice listener is closed"),
            Self::AlreadyRunning => formatter.write_str("voice listener is already running"),
            Self::NotRunning => formatter.write_str("voice listener is not running"),
            Self::QueueFull => formatter.write_str("voice transcript queue is full"),
            Self::Thread { source } => {
                write!(formatter, "could not start voice listener worker: {source}")
            }
        }
    }
}

impl std::error::Error for VoiceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Thread { source } => Some(source),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceListenerSnapshot {
    pub phase: VoiceListenerPhase,
    pub status: VoiceListenerStatus,
    pub generation: Option<u64>,
    pub window_active: bool,
    pub revision: u64,
    pub queued_transcripts: usize,
}

struct VoiceState {
    core: VoiceListenerCore,
    inbox: VecDeque<String>,
    closed: bool,
}

struct VoiceShared {
    state: Mutex<VoiceState>,
    condvar: Condvar,
    wake: Arc<WakeNotify>,
}

#[derive(Clone)]
struct VoiceWorkerHandle {
    stop: Arc<AtomicBool>,
    child_pid: Arc<Mutex<Option<u32>>>,
}

struct VoiceWorkerContext {
    shared: Arc<VoiceShared>,
    generation: u64,
    handle: VoiceWorkerHandle,
    gate: VoiceWindowGate,
}

type VoiceWorkerRunner = Arc<dyn Fn(VoiceWorkerContext) + Send + Sync>;

pub struct VoiceListener {
    shared: Arc<VoiceShared>,
    worker: Option<VoiceWorkerHandle>,
    gate: VoiceWindowGate,
    wake: Arc<WakeNotify>,
    runner: Option<VoiceWorkerRunner>,
}

impl VoiceListener {
    pub fn new(wake: Arc<WakeNotify>) -> Self {
        Self {
            shared: Arc::new(VoiceShared {
                state: Mutex::new(VoiceState {
                    core: VoiceListenerCore::new(),
                    inbox: VecDeque::with_capacity(MAX_VOICE_TRANSCRIPTS),
                    closed: false,
                }),
                condvar: Condvar::new(),
                wake: Arc::clone(&wake),
            }),
            worker: None,
            gate: voice_commands::new_voice_window_gate(true),
            wake,
            runner: None,
        }
    }

    #[cfg(test)]
    fn with_runner(wake: Arc<WakeNotify>, runner: VoiceWorkerRunner) -> Self {
        let mut listener = Self::new(wake);
        listener.runner = Some(runner);
        listener
    }

    pub fn snapshot(&self) -> VoiceListenerSnapshot {
        let state = lock_unpoisoned(&self.shared.state);
        VoiceListenerSnapshot {
            phase: state.core.phase(),
            status: state.core.status(),
            generation: state.core.generation(),
            window_active: state.core.window_active(),
            revision: state.core.revision(),
            queued_transcripts: state.inbox.len(),
        }
    }

    pub fn revision(&self) -> u64 {
        lock_unpoisoned(&self.shared.state).core.revision()
    }

    pub fn status(&self) -> VoiceListenerStatus {
        lock_unpoisoned(&self.shared.state).core.status()
    }

    pub fn is_active(&self) -> bool {
        lock_unpoisoned(&self.shared.state).core.is_active()
    }

    pub fn start(&mut self) -> Result<u64, VoiceError> {
        let generation = {
            let mut state = lock_unpoisoned(&self.shared.state);
            if state.closed {
                return Err(VoiceError::Closed);
            }
            state.core.start().ok_or(VoiceError::AlreadyRunning)?
        };
        let handle = VoiceWorkerHandle {
            stop: Arc::new(AtomicBool::new(false)),
            child_pid: Arc::new(Mutex::new(None)),
        };
        let context = VoiceWorkerContext {
            shared: Arc::clone(&self.shared),
            generation,
            handle: handle.clone(),
            gate: self.gate.clone(),
        };
        let runner = self.runner.clone();
        if let Err(source) = thread::Builder::new()
            .name("rune-voice-listener".to_owned())
            .spawn(move || match runner {
                Some(runner) => runner(context),
                None => run_voice_worker(context),
            })
        {
            let mut state = lock_unpoisoned(&self.shared.state);
            state.core.note_failed(
                generation,
                format!("Could not start voice listener: {source}."),
            );
            drop(state);
            self.shared.condvar.notify_all();
            self.wake.wake();
            return Err(VoiceError::Thread { source });
        }
        self.worker = Some(handle);
        self.shared.condvar.notify_all();
        self.wake.wake();
        Ok(generation)
    }

    fn request_worker_stop(&self) {
        if let Some(worker) = self.worker.as_ref() {
            worker.stop.store(true, Ordering::SeqCst);
            voice_commands::kill_child_in_slot(&worker.child_pid);
        }
        voice_commands::wake_voice_listener(&self.gate);
    }

    pub fn stop(&mut self) -> Result<bool, VoiceError> {
        let generation = {
            let mut state = lock_unpoisoned(&self.shared.state);
            if state.closed {
                return Err(VoiceError::Closed);
            }
            state.core.stop()
        };
        if let Some(generation) = generation {
            if self.worker.is_some() {
                self.request_worker_stop();
            } else {
                let mut state = lock_unpoisoned(&self.shared.state);
                state.core.note_worker_stopped(generation);
                drop(state);
            }
            self.shared.condvar.notify_all();
            self.wake.wake();
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn set_window_active(&mut self, active: bool) -> bool {
        let changed = {
            let mut state = lock_unpoisoned(&self.shared.state);
            state.core.set_window_active(active)
        };
        voice_commands::set_voice_window_active(&self.gate, active);
        if changed {
            self.shared.condvar.notify_all();
            self.wake.wake();
        }
        changed
    }

    pub fn push_transcript(&mut self, transcript: String) -> Result<(), VoiceError> {
        enqueue_transcript(&self.shared, transcript)
    }

    pub fn drain_transcripts(&mut self) -> Vec<String> {
        let mut state = lock_unpoisoned(&self.shared.state);
        state.inbox.drain(..).collect()
    }

    pub fn shutdown(&mut self) {
        let generation = {
            let mut state = lock_unpoisoned(&self.shared.state);
            state.closed = true;
            state.inbox.clear();
            state.core.stop()
        };
        if let Some(generation) = generation
            && self.worker.is_none()
        {
            let mut state = lock_unpoisoned(&self.shared.state);
            state.core.note_worker_stopped(generation);
        }
        self.request_worker_stop();
        self.shared.condvar.notify_all();
        self.wake.wake();
    }

    pub fn reopen_after_rejected_shutdown(&mut self) -> bool {
        let changed = {
            let mut state = lock_unpoisoned(&self.shared.state);
            if !state.closed {
                return false;
            }
            state.closed = false;
            state.inbox.clear();
            state.core.cancel_stopping_for_reopen();
            true
        };
        if changed {
            self.shared.condvar.notify_all();
            self.wake.wake();
        }
        changed
    }

    #[cfg(test)]
    pub(super) fn wait_for_phase(&self, phase: VoiceListenerPhase, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = lock_unpoisoned(&self.shared.state);
        while state.core.phase() != phase {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            state = wait_timeout_unpoisoned(
                &self.shared.condvar,
                state,
                deadline.saturating_duration_since(now),
            );
        }
        true
    }
}

impl Drop for VoiceListener {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn enqueue_transcript(shared: &VoiceShared, transcript: String) -> Result<(), VoiceError> {
    {
        let mut state = lock_unpoisoned(&shared.state);
        if state.closed {
            return Err(VoiceError::Closed);
        }
        if !state.core.is_active() {
            return Err(VoiceError::NotRunning);
        }
        if state.inbox.len() >= MAX_VOICE_TRANSCRIPTS {
            return Err(VoiceError::QueueFull);
        }
        state.inbox.push_back(transcript);
    }
    shared.condvar.notify_all();
    shared.wake.wake();
    Ok(())
}

fn apply_worker_status(shared: &VoiceShared, generation: u64, status: &DictationStatus) -> bool {
    let changed = {
        let mut state = lock_unpoisoned(&shared.state);
        if state.core.generation() != Some(generation) {
            return false;
        }
        match status {
            DictationStatus::Listening => {
                let mut changed = state.core.set_window_active(true);
                if matches!(state.core.lifecycle(), VoiceLifecycle::Starting { .. }) {
                    changed |= state.core.notice_started(generation);
                }
                changed
            }
            DictationStatus::Paused => {
                let mut changed = state.core.set_window_active(false);
                if matches!(state.core.lifecycle(), VoiceLifecycle::Starting { .. }) {
                    changed |= state.core.notice_started(generation);
                }
                changed
            }
            DictationStatus::Stopped => state.core.note_worker_stopped(generation),
            DictationStatus::HexUnavailable => state.core.note_failed(
                generation,
                "Hex is not running. Start Hex (hex start), then re-enable voice commands."
                    .to_owned(),
            ),
            DictationStatus::Failed(message) => state.core.note_failed(generation, message.clone()),
        }
    };
    if changed {
        shared.condvar.notify_all();
    }
    changed
}

fn run_voice_worker(context: VoiceWorkerContext) {
    let hex_bin = voice_commands::hex_binary();
    let dictation_status = Arc::new(Mutex::new(DictationStatus::Stopped));
    let status_for_wake = Arc::clone(&dictation_status);
    let shared_for_wake = Arc::clone(&context.shared);
    let generation = context.generation;
    let wake: VoiceWake = Arc::new(move || {
        let status = match status_for_wake.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        if apply_worker_status(&shared_for_wake, generation, &status) {
            shared_for_wake.wake.wake();
        }
    });
    let shared_for_execute = Arc::clone(&context.shared);
    let execute = move |intent: VoiceIntent| {
        let phrase = intent.name().replace('_', " ");
        match enqueue_transcript(&shared_for_execute, phrase) {
            Ok(()) => Ok("queued".to_owned()),
            Err(VoiceError::Closed | VoiceError::NotRunning) => Ok("stopped".to_owned()),
            Err(error) => Err(error.to_string()),
        }
    };
    let exit_code = voice_commands::listen_loop(
        DictationContext {
            hex_bin: &hex_bin,
            stop: context.handle.stop.as_ref(),
            status: dictation_status.as_ref(),
            window_gate: &context.gate,
            child_pid: context.handle.child_pid.as_ref(),
            wake: Some(wake),
        },
        execute,
        |_transcript| {},
    );
    let final_status = match dictation_status.lock() {
        Ok(guard) => guard.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    };
    let final_state = if exit_code == 0 {
        DictationStatus::Stopped
    } else if matches!(
        final_status,
        DictationStatus::Failed(_) | DictationStatus::HexUnavailable
    ) {
        final_status
    } else {
        DictationStatus::Failed(format!("voice listener exited with status {exit_code}"))
    };
    if apply_worker_status(&context.shared, generation, &final_state) {
        context.shared.wake.wake();
    }
    context.shared.condvar.notify_all();
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_VOICE_TRANSCRIPTS, VoiceError, VoiceLifecycle, VoiceListener, VoiceListenerCore,
        VoiceListenerPhase,
    };
    use crate::rune_app::bridge::wake::WakeNotify;
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn lifecycle_transitions_are_generation_fenced() {
        let mut core = VoiceListenerCore::new();
        assert_eq!(core.phase(), VoiceListenerPhase::Stopped);
        let first = core.start().expect("first start generation");
        assert_eq!(core.phase(), VoiceListenerPhase::Starting);
        assert!(core.notice_started(first));
        assert_eq!(core.phase(), VoiceListenerPhase::Listening);
        assert!(!core.notice_started(first));
        assert!(core.set_window_active(false));
        assert_eq!(core.phase(), VoiceListenerPhase::Paused);
        assert!(core.set_window_active(true));
        assert_eq!(core.phase(), VoiceListenerPhase::Listening);
        let stopping = core.stop().expect("stop generation");
        assert_eq!(stopping, first);
        assert_eq!(core.phase(), VoiceListenerPhase::Stopping);
        assert!(!core.note_worker_stopped(first + 1));
        assert!(core.note_worker_stopped(first));
        assert_eq!(core.phase(), VoiceListenerPhase::Stopped);
        let second = core.start().expect("second start generation");
        assert!(second > first);
        assert!(matches!(core.lifecycle(), &VoiceLifecycle::Starting { .. }));
        assert!(!core.note_failed(first, "stale".to_owned()));
        assert!(core.note_failed(second, "Hex missing".to_owned()));
        assert_eq!(core.phase(), VoiceListenerPhase::Failed);
        assert_eq!(core.status().message(), "Hex missing");
    }

    #[test]
    fn worker_lifecycle_pauses_with_window_and_drains_bounded_transcripts() -> Result<(), String> {
        let wake = Arc::new(WakeNotify::new());
        let runner: super::VoiceWorkerRunner = Arc::new(|context| {
            let _ = super::apply_worker_status(
                &context.shared,
                context.generation,
                &crate::voice_commands::VoiceListenerStatus::Listening,
            );
            context.shared.wake.wake();
            let mut state = super::lock_unpoisoned(&context.shared.state);
            while !context.handle.stop.load(super::Ordering::SeqCst) {
                state = match context.shared.condvar.wait(state) {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                };
            }
            drop(state);
            let _ = super::apply_worker_status(
                &context.shared,
                context.generation,
                &crate::voice_commands::VoiceListenerStatus::Stopped,
            );
            context.shared.wake.wake();
        });
        let mut listener = VoiceListener::with_runner(wake, runner);
        let generation = listener.start().map_err(|error| error.to_string())?;
        assert!(listener.wait_for_phase(VoiceListenerPhase::Listening, Duration::from_secs(2)));
        assert!(matches!(
            listener.snapshot().status,
            super::VoiceListenerStatus::Listening
        ));
        assert!(listener.set_window_active(false));
        assert_eq!(listener.snapshot().phase, VoiceListenerPhase::Paused);
        assert!(listener.set_window_active(true));
        assert_eq!(listener.snapshot().phase, VoiceListenerPhase::Listening);
        listener
            .push_transcript("start recording".to_owned())
            .map_err(|error| error.to_string())?;
        for index in 0..(MAX_VOICE_TRANSCRIPTS - 1) {
            listener
                .push_transcript(format!("extra {index}"))
                .map_err(|error| error.to_string())?;
        }
        assert!(matches!(
            listener.push_transcript("overflow".to_owned()),
            Err(VoiceError::QueueFull)
        ));
        let drained = listener.drain_transcripts();
        assert_eq!(drained.len(), MAX_VOICE_TRANSCRIPTS);
        assert_eq!(drained.first().map(String::as_str), Some("start recording"));
        assert!(listener.stop().map_err(|error| error.to_string())?);
        assert!(listener.wait_for_phase(VoiceListenerPhase::Stopped, Duration::from_secs(2)));
        assert_eq!(listener.snapshot().generation, None);
        assert!(matches!(
            listener.push_transcript("stop recording".to_owned()),
            Err(VoiceError::NotRunning)
        ));
        let next = listener.start().map_err(|error| error.to_string())?;
        assert!(next > generation);
        listener.shutdown();
        assert!(matches!(
            listener.start(),
            Err(VoiceError::Closed | VoiceError::AlreadyRunning)
        ));
        Ok(())
    }

    #[test]
    fn worker_status_updates_are_generation_fenced_and_map_unavailable_to_failure()
    -> Result<(), String> {
        use super::{DictationStatus, VoiceListenerStatus, apply_worker_status, lock_unpoisoned};
        let wake = Arc::new(WakeNotify::new());
        let listener = VoiceListener::new(wake);
        let generation = {
            let mut state = lock_unpoisoned(&listener.shared.state);
            state
                .core
                .start()
                .ok_or_else(|| "voice listener did not start".to_owned())?
        };
        assert!(apply_worker_status(
            &listener.shared,
            generation,
            &DictationStatus::Listening
        ));
        assert_eq!(listener.snapshot().phase, VoiceListenerPhase::Listening);
        assert!(!apply_worker_status(
            &listener.shared,
            generation.saturating_add(1),
            &DictationStatus::Failed("stale worker".to_owned())
        ));
        assert_eq!(listener.snapshot().phase, VoiceListenerPhase::Listening);
        assert!(apply_worker_status(
            &listener.shared,
            generation,
            &DictationStatus::HexUnavailable
        ));
        assert_eq!(listener.snapshot().phase, VoiceListenerPhase::Failed);
        assert!(matches!(
            listener.snapshot().status,
            VoiceListenerStatus::Failed(message) if message.contains("Hex is not running")
        ));
        Ok(())
    }
}
