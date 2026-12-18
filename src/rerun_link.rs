use std::{
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    thread,
    time::{Duration, Instant},
};

use crate::process_supervisor::{NotificationRegistry, SnapshotSubscription};
use prophesee_events::viewer_control::{ControlError, PlaybackCursor, ViewerConnection};

const RETRY_BUDGET: Duration = Duration::from_secs(10);
const RETRY_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkStatus {
    Independent,
    Connecting,
    Following { sensor_time_us: u64 },
    Waiting(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum LinkLifecycle {
    #[default]
    Independent,
    Linked {
        target: (PathBuf, String),
        status: LinkStatus,
    },
    Unavailable {
        message: String,
    },
    Closed,
}

impl LinkLifecycle {
    fn is_linked(&self) -> bool {
        matches!(self, Self::Linked { .. })
    }

    fn is_closed(&self) -> bool {
        matches!(self, Self::Closed)
    }

    fn target(&self) -> Option<&(PathBuf, String)> {
        match self {
            Self::Linked { target, .. } => Some(target),
            _ => None,
        }
    }

    fn status(&self) -> LinkStatus {
        match self {
            Self::Linked { status, .. } => status.clone(),
            Self::Unavailable { message } => LinkStatus::Waiting(message.clone()),
            Self::Independent | Self::Closed => LinkStatus::Independent,
        }
    }

    fn set_status(&mut self, status: LinkStatus) {
        if let Self::Linked {
            status: current, ..
        } = self
        {
            *current = status;
        }
    }

    fn configure(&mut self, target: Option<(PathBuf, String)>) {
        if matches!(&*self, Self::Closed | Self::Unavailable { .. }) {
            return;
        }
        *self = match target {
            Some(target) => Self::Linked {
                target,
                status: LinkStatus::Connecting,
            },
            None => Self::Independent,
        };
    }

    fn close(&mut self) {
        *self = Self::Closed;
    }
}

#[derive(Clone)]
struct LinkState {
    generation: u64,
    pending: Option<PlaybackCursor>,
    last_submitted: Option<PlaybackCursor>,
    last_attempted: Option<PlaybackCursor>,
    attempts: u64,
    lifecycle: LinkLifecycle,
}

impl LinkState {
    fn status(&self) -> LinkStatus {
        self.lifecycle.status()
    }

    fn enabled(&self) -> bool {
        self.lifecycle.is_linked()
    }
}

struct Shared {
    state: Mutex<LinkState>,
    wake: Condvar,
    #[cfg(test)]
    state_changed: Condvar,
    notifications: Arc<NotificationRegistry>,
    retry_budget: Duration,
}

impl Shared {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, LinkState> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                eprintln!("playback link state lock was poisoned: {poisoned}");
                let mut guard = poisoned.into_inner();
                guard.pending = None;
                guard.lifecycle = LinkLifecycle::Unavailable {
                    message: "The playback link state was interrupted. Restart Prophesee Capture, then link playback again.".into(),
                };
                guard
            }
        }
    }

    fn wait_state<'a>(
        &self,
        guard: std::sync::MutexGuard<'a, LinkState>,
    ) -> std::sync::MutexGuard<'a, LinkState> {
        match self.wake.wait(guard) {
            Ok(guard) => guard,
            Err(poisoned) => {
                eprintln!("playback link wait lock was poisoned: {poisoned}");
                let mut guard = poisoned.into_inner();
                guard.pending = None;
                guard.lifecycle = LinkLifecycle::Unavailable {
                    message: "The playback link state was interrupted. Restart Prophesee Capture, then link playback again.".into(),
                };
                guard
            }
        }
    }
}

pub struct PlaybackLink {
    shared: Arc<Shared>,
}

impl Default for PlaybackLink {
    fn default() -> Self {
        Self::new()
    }
}

impl PlaybackLink {
    pub fn new() -> Self {
        Self::with_retry_budget(RETRY_BUDGET)
    }

    fn with_retry_budget(retry_budget: Duration) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(LinkState {
                generation: 0,
                pending: None,
                last_submitted: None,
                last_attempted: None,
                attempts: 0,
                lifecycle: LinkLifecycle::Independent,
            }),
            wake: Condvar::new(),
            #[cfg(test)]
            state_changed: Condvar::new(),
            notifications: Arc::new(NotificationRegistry::default()),
            retry_budget,
        });
        let worker = Arc::clone(&shared);
        if let Err(error) = thread::Builder::new()
            .name("rerun-playback-clock".into())
            .spawn(move || run(worker))
        {
            shared.lock_state().lifecycle = LinkLifecycle::Unavailable {
                message: format!(
                    "Cannot start the playback worker: {error}. Restart Prophesee Capture, then link playback again."
                ),
            };
        }
        Self { shared }
    }

    pub fn configure(&self, target: Option<(PathBuf, String)>) {
        let mut state = self.shared.lock_state();
        let Some(generation) = state.generation.checked_add(1) else {
            state.lifecycle = LinkLifecycle::Unavailable {
                message: "The playback link generation is exhausted. Restart Prophesee Capture, then link playback again.".into(),
            };
            drop(state);
            self.shared.notifications.notify();
            return;
        };
        state.generation = generation;
        state.pending = None;
        state.last_submitted = None;
        state.last_attempted = None;
        state.attempts = 0;
        state.lifecycle.configure(target);
        self.shared.wake.notify_one();
        drop(state);
        self.shared.notifications.notify();
    }

    pub fn subscribe(&self) -> SnapshotSubscription {
        self.shared.notifications.subscribe()
    }

    pub fn enabled(&self) -> bool {
        self.shared.lock_state().enabled()
    }

    pub fn submit(&self, sensor_time_us: u64, playing: bool) {
        let cursor = PlaybackCursor {
            sensor_time_us,
            playing,
        };
        let mut state = self.shared.lock_state();
        if state.enabled() && state.last_submitted != Some(cursor) {
            state.pending = Some(cursor);
            state.last_submitted = Some(cursor);
            self.shared.wake.notify_one();
        }
    }

    pub fn status(&self) -> LinkStatus {
        self.shared.lock_state().status()
    }
}

impl Drop for PlaybackLink {
    fn drop(&mut self) {
        self.shared.lock_state().lifecycle.close();
        self.shared.wake.notify_one();
        self.shared.notifications.notify();
    }
}

fn run(shared: Arc<Shared>) {
    let budget = shared.retry_budget;
    let mut connection = None;
    let mut current_generation = 0;
    let mut retrying: Option<(PlaybackCursor, Instant)> = None;
    loop {
        let (generation, source, endpoint, cursor) = {
            let mut state = shared.lock_state();
            while !state.lifecycle.is_closed() && (!state.enabled() || state.pending.is_none()) {
                state = shared.wait_state(state);
            }
            if state.lifecycle.is_closed() {
                return;
            }
            let Some((source, endpoint)) = state.lifecycle.target().cloned() else {
                state.lifecycle.set_status(LinkStatus::Waiting(
                    "Playback link target is unavailable.".into(),
                ));
                continue;
            };
            let Some(cursor) = state.pending.take() else {
                continue;
            };
            (state.generation, source, endpoint, cursor)
        };
        if current_generation != generation {
            connection = None;
            current_generation = generation;
            retrying = None;
        }
        let retry_started = match retrying {
            Some((retry_cursor, started)) if retry_cursor == cursor => started,
            _ => Instant::now(),
        };
        let result = (|| {
            if connection.is_none() {
                connection = Some(ViewerConnection::connect(&endpoint)?);
            }
            let Some(client) = connection.as_mut() else {
                return Err(ControlError::Source(
                    "playback client connection is unavailable".into(),
                ));
            };
            client.seek_source(&source, cursor)
        })();
        let retrying_next = match &result {
            Ok(()) => {
                retrying = None;
                None
            }
            Err(error) => {
                if matches!(error, ControlError::Transport(_) | ControlError::Rpc(_)) {
                    connection = None;
                }
                let (status, retry) = attempt_status(
                    error,
                    &source,
                    &endpoint,
                    cursor,
                    retry_started.elapsed(),
                    budget,
                );
                let next = retry.then_some((cursor, retry_started));
                retrying = next;
                Some((status, retry))
            }
        };
        let (status, retry) = match retrying_next {
            Some(outcome) => outcome,
            None => (
                LinkStatus::Following {
                    sensor_time_us: cursor.sensor_time_us,
                },
                false,
            ),
        };
        let mut state = shared.lock_state();
        #[cfg(test)]
        let mut observed = false;
        if state.generation == generation && !state.lifecycle.is_closed() {
            state.attempts = state.attempts.saturating_add(1);
            state.last_attempted = Some(cursor);
            #[cfg(test)]
            {
                observed = true;
            }
        }
        let applied = state.generation == generation
            && !state.lifecycle.is_closed()
            && state.last_submitted == Some(cursor);
        let changed = applied && state.status() != status;
        if applied {
            state.lifecycle.set_status(status);
            if retry {
                state.pending = Some(cursor);
            }
            #[cfg(test)]
            {
                observed = true;
            }
        }
        #[cfg(test)]
        if observed {
            shared.state_changed.notify_all();
        }
        drop(state);
        if applied {
            if changed {
                shared.notifications.notify();
            }
            if retry {
                let state = shared.lock_state();
                match shared
                    .wake
                    .wait_timeout_while(state, RETRY_INTERVAL, |state| {
                        !state.lifecycle.is_closed()
                            && state.generation == generation
                            && state.pending == Some(cursor)
                    }) {
                    Ok((_state, _timeout)) => {}
                    Err(poisoned) => {
                        eprintln!("playback retry wait lock was poisoned: {poisoned}");
                        let (mut state, _) = poisoned.into_inner();
                        state.pending = None;
                        state.lifecycle = LinkLifecycle::Unavailable {
                            message: "The playback link state was interrupted. Restart Prophesee Capture, then link playback again.".into(),
                        };
                        drop(state);
                        shared.notifications.notify();
                    }
                }
            }
        }
    }
}

fn attempt_status(
    error: &ControlError,
    source: &Path,
    endpoint: &str,
    cursor: PlaybackCursor,
    elapsed: Duration,
    budget: Duration,
) -> (LinkStatus, bool) {
    if error.is_retryable() {
        if elapsed < budget {
            return (LinkStatus::Connecting, true);
        }
        return (
            LinkStatus::Waiting(retry_timeout_message(
                error, source, endpoint, cursor, budget,
            )),
            false,
        );
    }
    (
        LinkStatus::Waiting(describe_error(error, source, endpoint, cursor)),
        false,
    )
}

fn budget_label(budget: Duration) -> String {
    if budget.as_secs() > 0 {
        format!("{} s", budget.as_secs())
    } else {
        format!("{} ms", budget.as_millis())
    }
}

fn retry_timeout_message(
    error: &ControlError,
    source: &Path,
    endpoint: &str,
    cursor: PlaybackCursor,
    budget: Duration,
) -> String {
    let budget = budget_label(budget);
    match error {
        ControlError::NotLoaded => format!(
            "Rerun did not load {} at {} µs within {budget}. Wait for its import to finish, or move Capture inside the displayed sensor range, then unlink and link playback again.",
            source.display(),
            cursor.sensor_time_us
        ),
        ControlError::Timeout(_) => format!(
            "Rerun did not answer a playback request within {budget}. Check that Rerun is responsive, then unlink and link playback again."
        ),
        _ => format!(
            "Rerun playback control at {endpoint} did not answer within {budget}. Check that Rerun is still open, then unlink and link playback again."
        ),
    }
}

fn describe_error(
    error: &ControlError,
    source: &Path,
    endpoint: &str,
    cursor: PlaybackCursor,
) -> String {
    match error {
        ControlError::InvalidEndpoint => format!(
            "Rerun did not report a usable playback endpoint at {endpoint}. Reopen the recording in Rerun, then link playback again."
        ),
        ControlError::WrongSource => format!(
            "Rerun has a different active source. Open {} from Capture, then unlink and link playback again.",
            source.display()
        ),
        ControlError::NotLoaded => format!(
            "Rerun has not loaded {} at {} µs. Wait for its import to finish, then unlink and link playback again.",
            source.display(),
            cursor.sensor_time_us
        ),
        ControlError::InvalidTime => format!(
            "The sensor cursor at {} µs cannot be linked to this Rerun timeline. Seek inside the recording, then link playback again.",
            cursor.sensor_time_us
        ),
        ControlError::InvalidAcknowledgement => {
            "Rerun acknowledged a different source, timeline or cursor, so playback is not linked. Unlink and link playback again.".into()
        }
        ControlError::Source(error) => format!(
            "Rerun playback cannot use this source: {error}. Check that the MCAP still exists and is readable, then link playback again."
        ),
        ControlError::Runtime(error) => format!(
            "Cannot start the playback worker: {error}. Restart Prophesee Capture, then link playback again."
        ),
        ControlError::Transport(_) | ControlError::Rpc(_) | ControlError::Timeout(_) => format!(
            "Rerun playback control at {endpoint} did not answer. Check that Rerun is still open, then unlink and link playback again."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unused_local_endpoint() -> String {
        let listener =
            std::net::TcpListener::bind(("127.0.0.1", 0)).expect("reserve an unused loopback port");
        let port = listener.local_addr().expect("local port").port();
        drop(listener);
        format!("http://127.0.0.1:{port}")
    }

    fn wait_for(
        link: &PlaybackLink,
        timeout: Duration,
        predicate: impl Fn(&LinkState) -> bool,
    ) -> LinkState {
        let deadline = Instant::now() + timeout;
        let mut state = link.shared.state.lock().expect("playback state");
        loop {
            if predicate(&state) {
                return state.clone();
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "playback link did not reach the expected state"
            );
            let (next, _) = link
                .shared
                .state_changed
                .wait_timeout(state, remaining)
                .expect("playback state");
            state = next;
        }
    }

    fn assert_attempts_unchanged(
        link: &PlaybackLink,
        attempts: u64,
        timeout: Duration,
        message: &str,
    ) {
        let state = link.shared.state.lock().expect("playback state");
        let (state, outcome) = link
            .shared
            .state_changed
            .wait_timeout(state, timeout)
            .expect("playback state");
        assert!(outcome.timed_out(), "{message}");
        assert_eq!(state.attempts, attempts, "{message}");
    }

    fn cursor(sensor_time_us: u64, playing: bool) -> PlaybackCursor {
        PlaybackCursor {
            sensor_time_us,
            playing,
        }
    }

    #[test]
    fn rerun_link_is_optional_and_does_not_queue_unlinked_clocks() {
        let link = PlaybackLink::new();
        link.submit(100, false);
        let state = link.shared.state.lock().expect("rerun link test operation");
        assert!(!state.enabled());
        assert!(state.pending.is_none());
        assert_eq!(state.status(), LinkStatus::Independent);
    }

    #[test]
    fn rerun_link_worker_status_wakes_an_idle_subscriber() {
        let link = PlaybackLink::new();
        let subscription = link.subscribe();
        assert!(subscription.wait_timeout(Duration::ZERO));
        link.configure(Some((
            PathBuf::from("recording.mcap"),
            "http://remote.invalid:9876".into(),
        )));
        assert!(subscription.wait_timeout(Duration::ZERO));
        link.submit(100, false);
        assert!(subscription.wait_timeout(Duration::from_secs(2)));
        assert!(matches!(link.status(), LinkStatus::Waiting(_)));
    }

    #[test]
    fn rerun_link_unlink_clears_pending_generation_and_source() {
        let link = PlaybackLink::new();
        link.configure(Some((
            PathBuf::from("recording.mcap"),
            "http://127.0.0.1:1".into(),
        )));
        let generation = link
            .shared
            .state
            .lock()
            .expect("rerun link test operation")
            .generation;
        link.configure(None);
        let state = link.shared.state.lock().expect("rerun link test operation");
        assert!(state.generation > generation);
        assert!(!state.enabled());
        assert!(state.pending.is_none());
        assert_eq!(state.status(), LinkStatus::Independent);
    }

    #[test]
    fn rerun_link_pause_at_the_same_sensor_timestamp_is_not_deduplicated() {
        let link = PlaybackLink::new();
        link.configure(Some((
            PathBuf::from("recording.mcap"),
            "http://127.0.0.1:1".into(),
        )));
        link.submit(123_456, true);
        assert_eq!(
            link.shared
                .state
                .lock()
                .expect("rerun link test operation")
                .last_submitted,
            Some(cursor(123_456, true))
        );
        link.submit(123_456, false);
        assert_eq!(
            link.shared
                .state
                .lock()
                .expect("rerun link test operation")
                .last_submitted,
            Some(cursor(123_456, false))
        );
        link.configure(None);
        assert!(!link.enabled());
    }

    #[test]
    fn link_lifecycle_rejects_status_updates_outside_a_linked_target() {
        let mut lifecycle = LinkLifecycle::Independent;
        lifecycle.set_status(LinkStatus::Connecting);
        assert_eq!(lifecycle.status(), LinkStatus::Independent);
        assert!(!lifecycle.is_linked());

        lifecycle.configure(Some((
            PathBuf::from("/recordings/source.mcap"),
            "http://127.0.0.1:9876".into(),
        )));
        assert!(lifecycle.is_linked());
        assert_eq!(lifecycle.status(), LinkStatus::Connecting);
        lifecycle.set_status(LinkStatus::Following { sensor_time_us: 42 });
        assert_eq!(
            lifecycle.status(),
            LinkStatus::Following { sensor_time_us: 42 }
        );

        lifecycle.configure(None);
        assert!(!lifecycle.is_linked());
        assert_eq!(lifecycle.status(), LinkStatus::Independent);

        lifecycle.close();
        assert!(lifecycle.is_closed());
        lifecycle.configure(Some((
            PathBuf::from("/recordings/source.mcap"),
            "http://127.0.0.1:9876".into(),
        )));
        assert!(lifecycle.is_closed());
        assert!(!lifecycle.is_linked());
        assert_eq!(lifecycle.status(), LinkStatus::Independent);
    }

    #[test]
    fn unavailable_playback_lifecycle_is_not_overwritten_by_configuration() {
        let mut lifecycle = LinkLifecycle::Unavailable {
            message: "worker unavailable".into(),
        };
        lifecycle.configure(Some((
            PathBuf::from("/recordings/source.mcap"),
            "http://127.0.0.1:9876".into(),
        )));
        assert!(!lifecycle.is_linked());
        assert_eq!(
            lifecycle.status(),
            LinkStatus::Waiting("worker unavailable".into())
        );
        lifecycle.close();
        assert!(lifecycle.is_closed());
        assert_eq!(lifecycle.status(), LinkStatus::Independent);
    }

    #[test]
    fn retryable_link_attempts_stay_connecting_then_name_the_recovery() {
        let link = PlaybackLink::with_retry_budget(Duration::from_millis(250));
        link.configure(Some((
            PathBuf::from("/recordings/source.mcap"),
            unused_local_endpoint(),
        )));
        link.submit(1_000, true);
        let connecting = wait_for(&link, Duration::from_secs(2), |state| {
            state.attempts > 0 && state.status() == LinkStatus::Connecting
        });
        assert_eq!(connecting.last_attempted, Some(cursor(1_000, true)));
        let waiting = wait_for(&link, Duration::from_secs(2), |state| {
            matches!(state.status(), LinkStatus::Waiting(_))
        });
        let LinkStatus::Waiting(message) = waiting.status() else {
            unreachable!("waiting status");
        };
        assert!(
            message.contains("did not answer within 250 ms"),
            "{message}"
        );
        assert!(
            message.contains("unlink and link playback again"),
            "{message}"
        );
        let attempts = waiting.attempts;
        assert_attempts_unchanged(
            &link,
            attempts,
            Duration::from_millis(200),
            "a timed-out link must stop retrying until it is linked again",
        );
        link.configure(None);
    }

    #[test]
    fn unlinking_stops_retries_and_returns_to_independent() {
        let link = PlaybackLink::with_retry_budget(Duration::from_secs(5));
        link.configure(Some((
            PathBuf::from("/recordings/source.mcap"),
            unused_local_endpoint(),
        )));
        link.submit(2_000, false);
        let connecting = wait_for(&link, Duration::from_secs(2), |state| {
            state.attempts > 0 && state.status() == LinkStatus::Connecting
        });
        assert_eq!(connecting.last_attempted, Some(cursor(2_000, false)));
        link.configure(None);
        assert_eq!(link.status(), LinkStatus::Independent);
        let state = link.shared.state.lock().expect("rerun link test operation");
        assert!(state.pending.is_none());
        let attempts = state.attempts;
        let (state, outcome) = link
            .shared
            .state_changed
            .wait_timeout(state, Duration::from_millis(200))
            .expect("playback state");
        assert!(outcome.timed_out());
        assert_eq!(state.attempts, attempts);
    }

    #[test]
    fn a_newer_seek_supersedes_an_inflight_retry() {
        let link = PlaybackLink::with_retry_budget(Duration::from_secs(5));
        link.configure(Some((
            PathBuf::from("/recordings/source.mcap"),
            unused_local_endpoint(),
        )));
        link.submit(3_000, true);
        wait_for(&link, Duration::from_secs(2), |state| {
            state.last_attempted == Some(cursor(3_000, true))
        });
        link.submit(4_000, false);
        let seeked = wait_for(&link, Duration::from_secs(2), |state| {
            state.last_attempted == Some(cursor(4_000, false))
        });
        assert_eq!(seeked.status(), LinkStatus::Connecting);
        link.configure(None);
    }

    #[test]
    fn link_errors_name_the_cause_and_the_recovery() {
        let source = Path::new("/recordings/source.mcap");
        let (status, retry) = attempt_status(
            &ControlError::WrongSource,
            source,
            "http://127.0.0.1:9876",
            cursor(5_000, false),
            Duration::ZERO,
            RETRY_BUDGET,
        );
        assert!(!retry);
        let LinkStatus::Waiting(message) = status else {
            panic!("wrong source must wait visibly");
        };
        assert!(message.contains("different active source"), "{message}");
        assert!(
            message.contains("unlink and link playback again"),
            "{message}"
        );

        let (status, retry) = attempt_status(
            &ControlError::InvalidEndpoint,
            source,
            "http://127.0.0.1:0",
            cursor(5_000, false),
            Duration::ZERO,
            RETRY_BUDGET,
        );
        assert!(!retry);
        let LinkStatus::Waiting(message) = status else {
            panic!("invalid endpoint must wait visibly");
        };
        assert!(message.contains("usable playback endpoint"), "{message}");
        assert!(
            message.contains("Reopen the recording in Rerun"),
            "{message}"
        );

        let (status, retry) = attempt_status(
            &ControlError::InvalidAcknowledgement,
            source,
            "http://127.0.0.1:9876",
            cursor(5_000, false),
            Duration::ZERO,
            RETRY_BUDGET,
        );
        assert!(!retry);
        assert!(matches!(
            status,
            LinkStatus::Waiting(ref message)
                if message.contains("acknowledged a different source")
                    && message.contains("Unlink and link playback again")
        ));
    }

    #[test]
    fn loading_retries_within_the_budget_and_then_reports_the_timeout() {
        let source = Path::new("/recordings/source.mcap");
        let (status, retry) = attempt_status(
            &ControlError::NotLoaded,
            source,
            "http://127.0.0.1:9876",
            cursor(6_000, true),
            Duration::from_millis(1),
            RETRY_BUDGET,
        );
        assert!(retry);
        assert_eq!(status, LinkStatus::Connecting);

        let (status, retry) = attempt_status(
            &ControlError::NotLoaded,
            source,
            "http://127.0.0.1:9876",
            cursor(6_000, true),
            RETRY_BUDGET,
            RETRY_BUDGET,
        );
        assert!(!retry);
        let LinkStatus::Waiting(message) = status else {
            panic!("expired loading retries must wait visibly");
        };
        assert!(message.contains("did not load"), "{message}");
        assert!(message.contains("6000 µs"), "{message}");
        assert!(
            message.contains("unlink and link playback again"),
            "{message}"
        );
    }
}
