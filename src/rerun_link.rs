use std::{
    path::PathBuf,
    sync::{Arc, Condvar, Mutex},
    thread,
    time::Duration,
};

use prophesee_events::viewer_control::{ControlError, PlaybackCursor, ViewerConnection};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkStatus {
    Independent,
    Connecting,
    Following { sensor_time_us: u64 },
    Waiting(String),
}

impl LinkStatus {
    pub fn label(&self) -> String {
        match self {
            Self::Independent => "Playback independent".into(),
            Self::Connecting => "Linking source and sensor clock".into(),
            Self::Following { sensor_time_us } => format!(
                "Linked to Capture · sensor {:.6} s · {sensor_time_us} µs",
                *sensor_time_us as f64 / 1_000_000.0
            ),
            Self::Waiting(message) => format!("Link waiting · {message}"),
        }
    }
}

struct LinkState {
    generation: u64,
    target: Option<(PathBuf, String)>,
    pending: Option<PlaybackCursor>,
    last_submitted: Option<PlaybackCursor>,
    status: LinkStatus,
    closed: bool,
}

struct Shared {
    state: Mutex<LinkState>,
    wake: Condvar,
}

pub struct PlaybackLink {
    shared: Arc<Shared>,
}

impl PlaybackLink {
    pub fn new() -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(LinkState {
                generation: 0,
                target: None,
                pending: None,
                last_submitted: None,
                status: LinkStatus::Independent,
                closed: false,
            }),
            wake: Condvar::new(),
        });
        let worker = Arc::clone(&shared);
        if let Err(error) = thread::Builder::new()
            .name("rerun-playback-clock".into())
            .spawn(move || run(worker))
        {
            shared.state.lock().expect("playback state poisoned").status =
                LinkStatus::Waiting(format!("Cannot start playback worker: {error}"));
        }
        Self { shared }
    }

    pub fn configure(&self, target: Option<(PathBuf, String)>) {
        let mut state = self.shared.state.lock().expect("playback state poisoned");
        state.generation = state.generation.wrapping_add(1);
        state.target = target;
        state.pending = None;
        state.last_submitted = None;
        state.status = if state.target.is_some() {
            LinkStatus::Connecting
        } else {
            LinkStatus::Independent
        };
        self.shared.wake.notify_one();
    }

    pub fn enabled(&self) -> bool {
        self.shared
            .state
            .lock()
            .expect("playback state poisoned")
            .target
            .is_some()
    }

    pub fn submit(&self, sensor_time_us: u64, playing: bool) {
        let cursor = PlaybackCursor {
            sensor_time_us,
            playing,
        };
        let mut state = self.shared.state.lock().expect("playback state poisoned");
        if state.target.is_some() && state.last_submitted != Some(cursor) {
            state.pending = Some(cursor);
            state.last_submitted = Some(cursor);
            self.shared.wake.notify_one();
        }
    }

    pub fn status(&self) -> LinkStatus {
        self.shared
            .state
            .lock()
            .expect("playback state poisoned")
            .status
            .clone()
    }
}

impl Drop for PlaybackLink {
    fn drop(&mut self) {
        self.shared
            .state
            .lock()
            .expect("playback state poisoned")
            .closed = true;
        self.shared.wake.notify_one();
    }
}

fn run(shared: Arc<Shared>) {
    let mut connection = None;
    let mut current_generation = 0;
    loop {
        let (generation, source, endpoint, cursor) = {
            let mut state = shared.state.lock().expect("playback state poisoned");
            while !state.closed && (state.target.is_none() || state.pending.is_none()) {
                state = shared.wake.wait(state).expect("playback state poisoned");
            }
            if state.closed {
                return;
            }
            let (source, endpoint) = state.target.clone().expect("active playback target");
            (
                state.generation,
                source,
                endpoint,
                state.pending.take().expect("pending clock position"),
            )
        };
        if current_generation != generation {
            connection = None;
            current_generation = generation;
        }
        let result = (|| {
            if connection.is_none() {
                connection = Some(ViewerConnection::connect(&endpoint)?);
            }
            connection
                .as_mut()
                .expect("connected playback client")
                .seek_source(&source, cursor)
        })();
        let retry = result
            .as_ref()
            .err()
            .is_some_and(ControlError::is_retryable);
        let status = match result {
            Ok(()) => LinkStatus::Following {
                sensor_time_us: cursor.sensor_time_us,
            },
            Err(error) => {
                if matches!(error, ControlError::Transport(_) | ControlError::Rpc(_)) {
                    connection = None;
                }
                LinkStatus::Waiting(error.to_string())
            }
        };
        let mut state = shared.state.lock().expect("playback state poisoned");
        if state.generation == generation && !state.closed && state.last_submitted == Some(cursor) {
            state.status = status;
            if retry && state.pending.is_none() {
                state.pending = Some(cursor);
                drop(shared.wake.wait_timeout(state, Duration::from_millis(100)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rerun_link_is_optional_and_does_not_queue_unlinked_clocks() {
        let link = PlaybackLink::new();
        link.submit(100, false);
        let state = link.shared.state.lock().unwrap();
        assert!(state.target.is_none());
        assert!(state.pending.is_none());
        assert_eq!(state.status, LinkStatus::Independent);
    }

    #[test]
    fn rerun_link_unlink_clears_pending_generation_and_source() {
        let link = PlaybackLink::new();
        link.configure(Some((
            PathBuf::from("recording.mcap"),
            "http://127.0.0.1:1".into(),
        )));
        let generation = link.shared.state.lock().unwrap().generation;
        link.configure(None);
        let state = link.shared.state.lock().unwrap();
        assert!(state.generation > generation);
        assert!(state.target.is_none());
        assert!(state.pending.is_none());
        assert_eq!(state.status, LinkStatus::Independent);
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
            link.shared.state.lock().unwrap().last_submitted,
            Some(PlaybackCursor {
                sensor_time_us: 123_456,
                playing: true
            })
        );
        link.submit(123_456, false);
        assert_eq!(
            link.shared.state.lock().unwrap().last_submitted,
            Some(PlaybackCursor {
                sensor_time_us: 123_456,
                playing: false
            })
        );
        link.configure(None);
        assert!(!link.enabled());
    }
}
