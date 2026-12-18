use std::fmt::{Display, Formatter};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use prophesee_events::viewer_control::{PlaybackCursor, ViewerConnection};

use super::wake::{WakeNotify, lock_unpoisoned, wait_timeout_unpoisoned, wait_unpoisoned};

const RETRY_BUDGET: Duration = Duration::from_secs(10);
const RETRY_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkStatus {
    Independent,
    Connecting,
    Following { sensor_time_us: u64 },
    Waiting(String),
}

impl LinkStatus {
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Independent => "independent",
            Self::Connecting => "connecting",
            Self::Following { .. } => "following",
            Self::Waiting(_) => "waiting",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RerunLinkTarget {
    pub source: PathBuf,
    pub endpoint: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RerunCursor {
    pub sensor_time_us: u64,
    pub playing: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RerunLinkLifecycle {
    Independent,
    Linked {
        target: RerunLinkTarget,
        status: LinkStatus,
    },
    Unavailable {
        message: String,
    },
    Closed,
}

impl Default for RerunLinkLifecycle {
    fn default() -> Self {
        Self::Independent
    }
}

impl RerunLinkLifecycle {
    pub fn enabled(&self) -> bool {
        matches!(self, Self::Linked { .. })
    }

    pub fn status(&self) -> LinkStatus {
        match self {
            Self::Linked { status, .. } => status.clone(),
            Self::Unavailable { message } => LinkStatus::Waiting(message.clone()),
            Self::Independent | Self::Closed => LinkStatus::Independent,
        }
    }

    pub fn target(&self) -> Option<&RerunLinkTarget> {
        match self {
            Self::Linked { target, .. } => Some(target),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub enum RerunLinkError {
    GenerationExhausted,
    Thread { source: std::io::Error },
}

impl Display for RerunLinkError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::GenerationExhausted => {
                formatter.write_str("playback link generation space is exhausted")
            }
            Self::Thread { source } => {
                write!(formatter, "could not start playback link worker: {source}")
            }
        }
    }
}

impl std::error::Error for RerunLinkError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Thread { source } => Some(source),
            Self::GenerationExhausted => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RerunLinkCore {
    generation: u64,
    pending: Option<RerunCursor>,
    last_submitted: Option<RerunCursor>,
    last_attempted: Option<RerunCursor>,
    attempts: u64,
    lifecycle: RerunLinkLifecycle,
    revision: u64,
}

impl Default for RerunLinkCore {
    fn default() -> Self {
        Self::new()
    }
}

impl RerunLinkCore {
    pub fn new() -> Self {
        Self {
            generation: 0,
            pending: None,
            last_submitted: None,
            last_attempted: None,
            attempts: 0,
            lifecycle: RerunLinkLifecycle::Independent,
            revision: 0,
        }
    }

    fn bump(&mut self) {
        self.revision = self.revision.wrapping_add(1).max(1);
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn enabled(&self) -> bool {
        self.lifecycle.enabled()
    }

    pub fn status(&self) -> LinkStatus {
        self.lifecycle.status()
    }

    pub fn lifecycle(&self) -> &RerunLinkLifecycle {
        &self.lifecycle
    }

    pub fn pending(&self) -> Option<RerunCursor> {
        self.pending
    }

    pub fn last_attempted(&self) -> Option<RerunCursor> {
        self.last_attempted
    }

    pub fn attempts(&self) -> u64 {
        self.attempts
    }

    pub fn configure(&mut self, target: Option<RerunLinkTarget>) -> Result<bool, RerunLinkError> {
        if matches!(
            &self.lifecycle,
            RerunLinkLifecycle::Closed | RerunLinkLifecycle::Unavailable { .. }
        ) {
            return Ok(false);
        }
        let Some(generation) = self.generation.checked_add(1) else {
            self.lifecycle = RerunLinkLifecycle::Unavailable {
                message: "The playback link generation is exhausted.".to_owned(),
            };
            self.bump();
            return Err(RerunLinkError::GenerationExhausted);
        };
        self.generation = generation;
        self.pending = None;
        self.last_submitted = None;
        self.last_attempted = None;
        self.attempts = 0;
        self.lifecycle = match target {
            Some(target) => RerunLinkLifecycle::Linked {
                target,
                status: LinkStatus::Connecting,
            },
            None => RerunLinkLifecycle::Independent,
        };
        self.bump();
        Ok(true)
    }

    pub fn submit(&mut self, cursor: RerunCursor) -> bool {
        if !self.enabled() || self.last_submitted == Some(cursor) {
            return false;
        }
        self.pending = Some(cursor);
        self.last_submitted = Some(cursor);
        true
    }

    pub fn take_work(&mut self) -> Option<(u64, RerunLinkTarget, RerunCursor)> {
        let target = self.lifecycle.target()?.clone();
        let cursor = self.pending?;
        self.last_attempted = Some(cursor);
        self.attempts = self.attempts.saturating_add(1);
        Some((self.generation, target, cursor))
    }

    pub fn note_waiting(&mut self, generation: u64, message: String) -> bool {
        if generation != self.generation {
            return false;
        }
        let RerunLinkLifecycle::Linked { status, .. } = &mut self.lifecycle else {
            return false;
        };
        *status = LinkStatus::Waiting(message);
        self.bump();
        true
    }

    pub fn note_following(&mut self, generation: u64, cursor: RerunCursor) -> bool {
        if generation != self.generation {
            return false;
        }
        let pending = self.pending;
        let next = LinkStatus::Following {
            sensor_time_us: cursor.sensor_time_us,
        };
        let changed = {
            let RerunLinkLifecycle::Linked { status, .. } = &mut self.lifecycle else {
                return false;
            };
            let changed = *status != next || pending == Some(cursor);
            *status = next;
            changed
        };
        if pending == Some(cursor) {
            self.pending = None;
        }
        if changed {
            self.bump();
        }
        changed
    }

    pub fn note_unavailable(&mut self, generation: u64, message: String) -> bool {
        if generation != self.generation {
            return false;
        }
        if !matches!(&self.lifecycle, RerunLinkLifecycle::Linked { .. }) {
            return false;
        }
        self.pending = None;
        self.lifecycle = RerunLinkLifecycle::Unavailable { message };
        self.bump();
        true
    }

    pub fn close(&mut self) -> bool {
        if matches!(&self.lifecycle, RerunLinkLifecycle::Closed) {
            return false;
        }
        self.lifecycle = RerunLinkLifecycle::Closed;
        self.pending = None;
        self.bump();
        true
    }

    pub fn reopen(&mut self) -> bool {
        if !matches!(&self.lifecycle, RerunLinkLifecycle::Closed) {
            return false;
        }
        let Some(generation) = self.generation.checked_add(1) else {
            self.lifecycle = RerunLinkLifecycle::Unavailable {
                message: "The playback link generation is exhausted.".to_owned(),
            };
            self.bump();
            return false;
        };
        self.generation = generation;
        self.pending = None;
        self.last_submitted = None;
        self.last_attempted = None;
        self.attempts = 0;
        self.lifecycle = RerunLinkLifecycle::Independent;
        self.bump();
        true
    }

    pub fn matches_target(&self, generation: u64, target: &RerunLinkTarget) -> bool {
        generation == self.generation
            && matches!(&self.lifecycle, RerunLinkLifecycle::Linked { target: active, .. } if active == target)
    }
}

struct LinkState {
    core: RerunLinkCore,
    closed: bool,
    active_worker: u64,
    next_worker_id: u64,
}

struct WorkerShared {
    state: Mutex<LinkState>,
    condvar: Condvar,
    wake: Arc<WakeNotify>,
    retry_budget: Duration,
    retry_interval: Duration,
}

pub struct RerunPlaybackLink {
    shared: Arc<WorkerShared>,
    worker: Option<JoinHandle<()>>,
    wake: Arc<WakeNotify>,
}

impl RerunPlaybackLink {
    pub fn new(wake: Arc<WakeNotify>) -> Self {
        Self {
            shared: Arc::new(WorkerShared {
                state: Mutex::new(LinkState {
                    core: RerunLinkCore::new(),
                    closed: false,
                    active_worker: 0,
                    next_worker_id: 1,
                }),
                condvar: Condvar::new(),
                wake: Arc::clone(&wake),
                retry_budget: RETRY_BUDGET,
                retry_interval: RETRY_INTERVAL,
            }),
            worker: None,
            wake,
        }
    }

    pub fn status(&self) -> LinkStatus {
        lock_unpoisoned(&self.shared.state).core.status()
    }

    pub fn enabled(&self) -> bool {
        lock_unpoisoned(&self.shared.state).core.enabled()
    }

    pub fn revision(&self) -> u64 {
        lock_unpoisoned(&self.shared.state).core.revision()
    }

    pub fn lifecycle(&self) -> RerunLinkLifecycle {
        lock_unpoisoned(&self.shared.state).core.lifecycle().clone()
    }

    pub fn configure(&mut self, target: Option<RerunLinkTarget>) -> Result<bool, RerunLinkError> {
        let changed = {
            let mut state = lock_unpoisoned(&self.shared.state);
            if state.closed {
                return Ok(false);
            }
            state.core.configure(target.clone())?
        };
        if changed && target.is_some() && self.worker.is_none() {
            let worker_id = {
                let mut state = lock_unpoisoned(&self.shared.state);
                let worker_id = state.next_worker_id;
                state.next_worker_id = state.next_worker_id.wrapping_add(1).max(1);
                state.active_worker = worker_id;
                worker_id
            };
            let worker_shared = Arc::clone(&self.shared);
            let handle = thread::Builder::new()
                .name("rune-rerun-playback-link".to_owned())
                .spawn(move || run_link_worker(worker_shared, worker_id))
                .map_err(|source| {
                    let mut state = lock_unpoisoned(&self.shared.state);
                    if state.active_worker == worker_id {
                        state.active_worker = 0;
                    }
                    RerunLinkError::Thread { source }
                })?;
            self.worker = Some(handle);
        }
        self.shared.condvar.notify_all();
        if changed {
            self.wake.wake();
        }
        Ok(changed)
    }

    pub fn submit(&mut self, sensor_time_us: u64, playing: bool) -> bool {
        let cursor = RerunCursor {
            sensor_time_us,
            playing,
        };
        let changed = {
            let mut state = lock_unpoisoned(&self.shared.state);
            state.core.submit(cursor)
        };
        if changed {
            self.shared.condvar.notify_all();
        }
        changed
    }

    pub fn shutdown(&mut self) {
        let changed = {
            let mut state = lock_unpoisoned(&self.shared.state);
            state.closed = true;
            state.active_worker = 0;
            state.core.close()
        };
        self.worker = None;
        self.shared.condvar.notify_all();
        if changed {
            self.wake.wake();
        }
    }

    pub fn reopen_after_rejected_shutdown(&mut self) -> bool {
        let changed = {
            let mut state = lock_unpoisoned(&self.shared.state);
            if !state.closed {
                return false;
            }
            state.closed = false;
            state.active_worker = 0;
            state.core.reopen();
            true
        };
        if changed {
            self.shared.condvar.notify_all();
            self.wake.wake();
        }
        changed
    }
}

impl Drop for RerunPlaybackLink {
    fn drop(&mut self) {
        self.shutdown();
    }
}

enum WorkerAction {
    Wait,
    Work(u64, RerunLinkTarget, RerunCursor),
}

fn run_link_worker(shared: Arc<WorkerShared>, worker_id: u64) {
    let mut connection: Option<(String, ViewerConnection)> = None;
    let mut retry: Option<(u64, Instant)> = None;
    loop {
        let action = {
            let mut state = lock_unpoisoned(&shared.state);
            if state.closed || state.active_worker != worker_id {
                return;
            }
            match state.core.take_work() {
                Some((generation, target, cursor)) => {
                    WorkerAction::Work(generation, target, cursor)
                }
                None => {
                    let mut state = wait_unpoisoned(&shared.condvar, state);
                    if state.closed || state.active_worker != worker_id {
                        return;
                    }
                    match state.core.take_work() {
                        Some((generation, target, cursor)) => {
                            WorkerAction::Work(generation, target, cursor)
                        }
                        None => WorkerAction::Wait,
                    }
                }
            }
        };
        let WorkerAction::Work(generation, target, cursor) = action else {
            continue;
        };
        if retry.map(|(retry_generation, _)| retry_generation) != Some(generation) {
            retry = None;
        }
        let matches = {
            let state = lock_unpoisoned(&shared.state);
            !state.closed
                && state.active_worker == worker_id
                && state.core.matches_target(generation, &target)
        };
        if !matches {
            continue;
        }
        let needs_connect = match &connection {
            Some((endpoint, _)) => endpoint != &target.endpoint,
            None => true,
        };
        if needs_connect {
            connection = None;
            match ViewerConnection::connect(&target.endpoint) {
                Ok(linked) => {
                    connection = Some((target.endpoint.clone(), linked));
                }
                Err(error) => {
                    let retryable = error.is_retryable();
                    note_link_failure(
                        &shared,
                        &mut retry,
                        worker_id,
                        generation,
                        error.to_string(),
                        retryable,
                    );
                    continue;
                }
            }
        }
        let seek = match connection.as_mut() {
            Some((_, active_connection)) => active_connection.seek_source_when_ready(
                &target.source,
                PlaybackCursor {
                    sensor_time_us: cursor.sensor_time_us,
                    playing: cursor.playing,
                },
            ),
            None => continue,
        };
        match seek {
            Ok(()) => {
                retry = None;
                let changed = {
                    let mut state = lock_unpoisoned(&shared.state);
                    if state.closed || state.active_worker != worker_id {
                        false
                    } else {
                        state.core.note_following(generation, cursor)
                    }
                };
                if changed {
                    shared.wake.wake();
                }
            }
            Err(error) => {
                let retryable = error.is_retryable();
                if !retryable {
                    connection = None;
                }
                note_link_failure(
                    &shared,
                    &mut retry,
                    worker_id,
                    generation,
                    error.to_string(),
                    retryable,
                );
            }
        }
    }
}

fn note_link_failure(
    shared: &Arc<WorkerShared>,
    retry: &mut Option<(u64, Instant)>,
    worker_id: u64,
    generation: u64,
    message: String,
    retryable: bool,
) {
    let still_owned = {
        let state = lock_unpoisoned(&shared.state);
        !state.closed && state.active_worker == worker_id
    };
    if !still_owned {
        *retry = None;
        return;
    }
    if !retryable {
        *retry = None;
        let changed = {
            let mut state = lock_unpoisoned(&shared.state);
            if state.closed || state.active_worker != worker_id {
                false
            } else {
                state.core.note_unavailable(generation, message)
            }
        };
        if changed {
            shared.wake.wake();
        }
        return;
    }
    let started = match *retry {
        Some((retry_generation, started)) if retry_generation == generation => started,
        _ => {
            let now = Instant::now();
            *retry = Some((generation, now));
            now
        }
    };
    if started.elapsed() >= shared.retry_budget {
        *retry = None;
        let changed = {
            let mut state = lock_unpoisoned(&shared.state);
            if state.closed || state.active_worker != worker_id {
                false
            } else {
                state.core.note_unavailable(generation, message)
            }
        };
        if changed {
            shared.wake.wake();
        }
        return;
    }
    let waiting = {
        let mut state = lock_unpoisoned(&shared.state);
        if state.closed || state.active_worker != worker_id {
            false
        } else {
            state.core.note_waiting(generation, message)
        }
    };
    if waiting {
        shared.wake.wake();
    }
    let state = lock_unpoisoned(&shared.state);
    let _state = wait_timeout_unpoisoned(&shared.condvar, state, shared.retry_interval);
}

#[cfg(test)]
mod tests {
    use super::{LinkStatus, RerunCursor, RerunLinkCore, RerunLinkLifecycle, RerunLinkTarget};
    use std::path::PathBuf;

    fn target() -> RerunLinkTarget {
        RerunLinkTarget {
            source: PathBuf::from("/recordings/source.mcap"),
            endpoint: "http://127.0.0.1:9876".to_owned(),
        }
    }

    #[test]
    fn configure_and_submit_replace_latest_cursor_and_fence_generations() -> Result<(), String> {
        let mut core = RerunLinkCore::new();
        assert_eq!(core.status(), LinkStatus::Independent);
        assert!(!core.submit(RerunCursor {
            sensor_time_us: 1,
            playing: false,
        }));
        assert!(
            core.configure(Some(target()))
                .map_err(|error| error.to_string())?
        );
        assert_eq!(core.status(), LinkStatus::Connecting);
        assert!(core.enabled());
        let first = RerunCursor {
            sensor_time_us: 10,
            playing: true,
        };
        let second = RerunCursor {
            sensor_time_us: 20,
            playing: true,
        };
        assert!(core.submit(first));
        assert!(!core.submit(first));
        assert!(core.submit(second));
        let (generation, _, cursor) = core.take_work().ok_or("missing work")?;
        assert_eq!(cursor, second);
        assert_eq!(core.pending(), Some(second));
        assert!(!core.note_following(generation + 1, first));
        assert!(core.note_following(generation, first));
        assert_eq!(core.status(), LinkStatus::Following { sensor_time_us: 10 });
        assert!(core.note_waiting(generation, "not loaded".to_owned()));
        assert_eq!(core.status(), LinkStatus::Waiting("not loaded".to_owned()));
        assert!(core.note_unavailable(generation, "viewer gone".to_owned()));
        assert!(matches!(
            core.lifecycle(),
            RerunLinkLifecycle::Unavailable { .. }
        ));
        assert!(
            !core
                .configure(Some(target()))
                .map_err(|error| error.to_string())?
        );
        Ok(())
    }

    #[test]
    fn closed_link_rejects_configuration_and_bad_generation_cleanup() -> Result<(), String> {
        let mut core = RerunLinkCore::new();
        assert!(core.close());
        assert!(!core.close());
        assert!(
            !core
                .configure(Some(target()))
                .map_err(|error| error.to_string())?
        );
        let mut fresh = RerunLinkCore::new();
        assert!(
            fresh
                .configure(Some(target()))
                .map_err(|error| error.to_string())?
        );
        let generation = fresh.generation();
        assert!(!fresh.note_unavailable(generation + 1, "stale".to_owned()));
        assert!(fresh.note_unavailable(generation, "gone".to_owned()));
        assert!(matches!(
            fresh.lifecycle(),
            &RerunLinkLifecycle::Unavailable { .. }
        ));
        Ok(())
    }
}
