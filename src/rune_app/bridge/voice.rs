use std::collections::VecDeque;
use std::fmt::{Display, Formatter};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
#[cfg(test)]
use std::time::{Duration, Instant};

#[cfg(test)]
use super::wake::wait_timeout_unpoisoned;
use super::wake::{WakeNotify, lock_unpoisoned, wait_unpoisoned};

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
    pub fn message(&self) -> &'static str {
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
    Stopped {
        next_generation: u64,
    },
    Starting {
        generation: u64,
    },
    Listening {
        generation: u64,
    },
    Paused {
        generation: u64,
    },
    Stopping {
        generation: u64,
    },
    Failed {
        generation: u64,
        message: String,
    },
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
            VoiceLifecycle::Starting { generation: current } => *current,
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
            VoiceLifecycle::Listening { generation } if !active => {
                Some(VoiceLifecycle::Paused {
                    generation: *generation,
                })
            }
            VoiceLifecycle::Paused { generation } if active => {
                Some(VoiceLifecycle::Listening {
                    generation: *generation,
                })
            }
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
    Thread {
        source: std::io::Error,
    },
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

struct VoiceStopSignal {
    state: Mutex<bool>,
    condvar: Condvar,
}

impl VoiceStopSignal {
    fn new() -> Self {
        Self {
            state: Mutex::new(false),
            condvar: Condvar::new(),
        }
    }

    fn request(&self) {
        let mut state = lock_unpoisoned(&self.state);
        *state = true;
        self.condvar.notify_all();
    }

    fn wait(&self) {
        let mut state = lock_unpoisoned(&self.state);
        while !*state {
            state = wait_unpoisoned(&self.condvar, state);
        }
    }
}

struct VoiceShared {
    state: Mutex<VoiceState>,
    condvar: Condvar,
    wake: Arc<WakeNotify>,
}

pub struct VoiceListener {
    shared: Arc<VoiceShared>,
    stop_signal: Option<Arc<VoiceStopSignal>>,
    wake: Arc<WakeNotify>,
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
            stop_signal: None,
            wake,
        }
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
        let stop_signal = Arc::new(VoiceStopSignal::new());
        let worker_shared = Arc::clone(&self.shared);
        let worker_stop = Arc::clone(&stop_signal);
        let error_shared = Arc::clone(&self.shared);
        let _handle = thread::Builder::new()
            .name("rune-voice-listener".to_owned())
            .spawn(move || run_voice_worker(worker_shared, generation, worker_stop))
            .map_err(|source| {
                let mut state = lock_unpoisoned(&error_shared.state);
                state
                    .core
                    .note_failed(generation, format!("Could not start voice listener: {source}."));
                VoiceError::Thread { source }
            })?;
        self.stop_signal = Some(stop_signal);
        self.shared.condvar.notify_all();
        self.wake.wake();
        Ok(generation)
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
            if let Some(stop_signal) = &self.stop_signal {
                stop_signal.request();
            } else {
                let mut state = lock_unpoisoned(&self.shared.state);
                state.core.note_worker_stopped(generation);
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
        if changed {
            self.shared.condvar.notify_all();
            self.wake.wake();
        }
        changed
    }

    pub fn push_transcript(&mut self, transcript: String) -> Result<(), VoiceError> {
        let changed = {
            let mut state = lock_unpoisoned(&self.shared.state);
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
            true
        };
        if changed {
            self.shared.condvar.notify_all();
            self.wake.wake();
        }
        Ok(())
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
        if let Some(generation) = generation {
            if let Some(stop_signal) = &self.stop_signal {
                stop_signal.request();
            } else {
                let mut state = lock_unpoisoned(&self.shared.state);
                state.core.note_worker_stopped(generation);
            }
        }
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

fn run_voice_worker(shared: Arc<VoiceShared>, generation: u64, stop: Arc<VoiceStopSignal>) {
    let changed = {
        let mut state = lock_unpoisoned(&shared.state);
        state.core.notice_started(generation)
    };
    if changed {
        shared.condvar.notify_all();
        shared.wake.wake();
    }
    stop.wait();
    let changed = {
        let mut state = lock_unpoisoned(&shared.state);
        state.core.note_worker_stopped(generation)
    };
    if changed {
        shared.condvar.notify_all();
        shared.wake.wake();
    }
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
        assert!(matches!(
            core.lifecycle(),
            &VoiceLifecycle::Starting { .. }
        ));
        assert!(!core.note_failed(first, "stale".to_owned()));
        assert!(core.note_failed(second, "Hex missing".to_owned()));
        assert_eq!(core.phase(), VoiceListenerPhase::Failed);
        assert_eq!(core.status().message(), "Hex missing");
    }

    #[test]
    fn worker_lifecycle_pauses_with_window_and_drains_bounded_transcripts()
    -> Result<(), String> {
        let wake = Arc::new(WakeNotify::new());
        let mut listener = VoiceListener::new(wake);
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
}
