use std::{fmt, net::IpAddr, path::Path, time::Duration};

use re_protos::{
    common::v1alpha1::TimeType,
    viewer_control::v1alpha1::{GetStateResponse, ViewerRecording},
};
use tonic::transport::Uri;

use crate::retry::{RetryClock, RetryPolicy, RetrySchedule, SystemRetryClock};

mod client;

const LOADING_RETRY: RetryPolicy = RetryPolicy::new(
    Duration::from_secs(10),
    Duration::from_millis(25),
    Duration::from_millis(100),
);

pub const SENSOR_TIMELINE: &str = "sensor_time";
pub const SENSOR_MICROSECONDS: &str = "sensor_time_us";

fn store_application_id(store_id: &str) -> Option<String> {
    let (_, rest) = store_id.split_once(':')?;
    let mut application_id = String::new();
    let mut characters = rest.chars();
    while let Some(character) = characters.next() {
        match character {
            ':' => return Some(application_id),
            '\\' => application_id.push(characters.next().unwrap_or('\\')),
            _ => application_id.push(character),
        }
    }
    None
}

pub fn source_recording<'a>(
    state: &'a GetStateResponse,
    application_id: &str,
) -> Option<&'a ViewerRecording> {
    state.recordings.iter().find(|recording| {
        store_application_id(&recording.store_id).is_some_and(|id| id == application_id)
    })
}

pub fn sensor_timeline_range(recording: &ViewerRecording) -> Option<(i64, i64)> {
    recording
        .timelines
        .iter()
        .find(|timeline| {
            timeline
                .timeline
                .as_ref()
                .is_some_and(|timeline| timeline.name == SENSOR_TIMELINE)
        })
        .filter(|timeline| timeline.time_type == TimeType::DurationNs as i32)
        .and_then(|timeline| timeline.time_range.as_ref())
        .filter(|range| range.end >= range.start)
        .map(|range| (range.start, range.end))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlaybackCursor {
    pub sensor_time_us: u64,
    pub playing: bool,
}

#[derive(Debug)]
pub enum ControlError {
    InvalidEndpoint,
    Runtime(std::io::Error),
    Transport(tonic::transport::Error),
    Rpc(tonic::Status),
    Timeout(tokio::time::error::Elapsed),
    Source(String),
    WrongSource,
    NotLoaded,
    InvalidTime,
    InvalidAcknowledgement,
}

impl fmt::Display for ControlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidEndpoint => f.write_str("Playback requires an explicit HTTP loopback endpoint and port."),
            Self::Runtime(error) => write!(f, "Cannot initialise playback worker: {error}"),
            Self::Transport(error) => write!(f, "Cannot connect to Rerun playback control: {error}"),
            Self::Rpc(error) => write!(f, "Rerun playback request failed: {error}"),
            Self::Timeout(error) => write!(f, "Rerun playback request timed out: {error}"),
            Self::Source(error) => f.write_str(error),
            Self::WrongSource => f.write_str("Rerun has a different active source. Capture remains independent."),
            Self::NotLoaded => f.write_str("Rerun has not loaded the requested sensor time yet. Capture remains independent."),
            Self::InvalidTime => f.write_str("The sensor timeline type or timestamp is invalid for playback linkage."),
            Self::InvalidAcknowledgement => f.write_str("Rerun acknowledged a different source, timeline or cursor. Playback is not confirmed."),
        }
    }
}

impl std::error::Error for ControlError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Runtime(error) => Some(error),
            Self::Transport(error) => Some(error),
            Self::Rpc(error) => Some(error),
            Self::Timeout(error) => Some(error),
            _ => None,
        }
    }
}

impl ControlError {
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::NotLoaded | Self::Transport(_) | Self::Timeout(_) => true,
            Self::Rpc(status) => matches!(
                status.code(),
                tonic::Code::Unavailable | tonic::Code::DeadlineExceeded
            ),
            _ => false,
        }
    }
}

fn retry_loading_with_clock<T>(
    policy: RetryPolicy,
    clock: &mut impl RetryClock,
    mut request: impl FnMut() -> Result<T, ControlError>,
) -> Result<T, ControlError> {
    let mut schedule = RetrySchedule::new(policy, clock.now());
    loop {
        match request() {
            Err(error) if error.is_retryable() => {
                let Some(delay) = schedule.next_delay(clock.now()) else {
                    return Err(error);
                };
                clock.sleep(delay);
            }
            result => return result,
        }
    }
}

fn retry_loading<T>(
    mut request: impl FnMut() -> Result<T, ControlError>,
) -> Result<T, ControlError> {
    retry_loading_with_clock(LOADING_RETRY, &mut SystemRetryClock, &mut request)
}

fn local_endpoint(raw: &str) -> Result<Uri, ControlError> {
    let Ok(uri) = raw.parse::<Uri>() else {
        return Err(ControlError::InvalidEndpoint);
    };
    let local = uri
        .host()
        .and_then(|host| host.trim_matches(['[', ']']).parse::<IpAddr>().ok())
        .is_some_and(|address| address.is_loopback());
    if uri.scheme_str() != Some("http")
        || !local
        || uri.port_u16().is_none_or(|port| port == 0)
        || uri
            .path_and_query()
            .is_some_and(|path| path.as_str() != "/" && !path.as_str().is_empty())
    {
        return Err(ControlError::InvalidEndpoint);
    }
    Ok(uri)
}

pub struct ViewerConnection {
    client: client::ViewerClient,
}

impl ViewerConnection {
    pub fn connect(endpoint: &str) -> Result<Self, ControlError> {
        Ok(Self {
            client: client::ViewerClient::connect(endpoint)?,
        })
    }

    pub fn state(&mut self) -> Result<GetStateResponse, ControlError> {
        self.client.state()
    }

    pub fn seek_source_when_ready(
        &mut self,
        source: &Path,
        cursor: PlaybackCursor,
    ) -> Result<(), ControlError> {
        retry_loading(|| self.seek_source(source, cursor))
    }

    pub fn seek_source_start_when_ready(
        &mut self,
        source: &Path,
        requested_start_us: u64,
    ) -> Result<(), ControlError> {
        retry_loading(|| {
            let application_id =
                super::importer::source_application_id(source).map_err(ControlError::Source)?;
            let state = self.state()?;
            let recording =
                source_recording(&state, &application_id).ok_or(ControlError::NotLoaded)?;
            let (start_ns, _) = sensor_timeline_range(recording).ok_or(ControlError::NotLoaded)?;
            let Ok(first_start_us) = u64::try_from(start_ns) else {
                return Err(ControlError::InvalidTime);
            };
            let first_start_us = first_start_us / 1_000;
            let start_us = if requested_start_us == 0 {
                first_start_us
            } else {
                requested_start_us.max(first_start_us)
            };
            self.seek_source(
                source,
                PlaybackCursor {
                    sensor_time_us: start_us,
                    playing: false,
                },
            )
        })
    }

    pub fn seek_source(
        &mut self,
        source: &Path,
        cursor: PlaybackCursor,
    ) -> Result<(), ControlError> {
        let application_id =
            super::importer::source_application_id(source).map_err(ControlError::Source)?;
        let state = self.state()?;
        let active = state
            .active_store_id
            .as_deref()
            .ok_or(ControlError::NotLoaded)?;
        if !store_application_id(active).is_some_and(|id| id == application_id) {
            return Err(ControlError::WrongSource);
        }
        let recording = state
            .recordings
            .iter()
            .find(|recording| recording.store_id == active)
            .ok_or(ControlError::NotLoaded)?;
        let sensor_time_ns = cursor
            .sensor_time_us
            .checked_mul(1000)
            .ok_or(ControlError::InvalidTime)?;
        let Ok(sensor_time_ns) = i64::try_from(sensor_time_ns) else {
            return Err(ControlError::InvalidTime);
        };
        let timeline = recording
            .timelines
            .iter()
            .find(|timeline| {
                timeline
                    .timeline
                    .as_ref()
                    .is_some_and(|timeline| timeline.name == SENSOR_TIMELINE)
            })
            .ok_or(ControlError::NotLoaded)?;
        if timeline.time_type != TimeType::DurationNs as i32 {
            return Err(ControlError::InvalidTime);
        }
        let range = timeline
            .time_range
            .as_ref()
            .ok_or(ControlError::NotLoaded)?;
        if sensor_time_ns < range.start || sensor_time_ns > range.end {
            return Err(ControlError::NotLoaded);
        }
        let response =
            self.client
                .seek_with_timeline(active.to_owned(), sensor_time_ns, cursor.playing)?;
        if response.store_id != active
            || response
                .timeline
                .as_ref()
                .is_none_or(|timeline| timeline.name != SENSOR_TIMELINE)
            || response.time_type != TimeType::DurationNs as i32
            || response
                .time
                .as_ref()
                .is_none_or(|time| time.time != sensor_time_ns)
        {
            return Err(ControlError::InvalidAcknowledgement);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn viewer_acknowledges_source_only_with_sensor_time_data() {
        use re_protos::common::v1alpha1::{TimeRange, Timeline};
        use re_protos::viewer_control::v1alpha1::{PlayState, ViewerTimeline};

        let recording = |application: &str, range: Option<(i64, i64)>| ViewerRecording {
            store_id: format!("Recording:{application}:recording"),
            timelines: range
                .into_iter()
                .map(|(start, end)| ViewerTimeline {
                    timeline: Some(Timeline {
                        name: SENSOR_TIMELINE.into(),
                    }),
                    time_type: TimeType::DurationNs as i32,
                    time_range: Some(TimeRange { start, end }),
                    current_time: None,
                })
                .collect(),
            current_time: None,
            location: String::new(),
            play_state: PlayState::Paused as i32,
        };
        let state = |recordings| GetStateResponse {
            recordings,
            ..GetStateResponse::default()
        };

        let loading = state(vec![recording("source", None)]);
        let loaded = state(vec![recording("source", Some((10, 20)))]);
        let other = state(vec![recording("other", Some((10, 20)))]);

        assert!(
            source_recording(&loading, "source").is_some(),
            "a loading source must still be identifiable"
        );
        assert_eq!(
            source_recording(&loaded, "source").and_then(sensor_timeline_range),
            Some((10, 20))
        );
        assert!(
            source_recording(&loading, "source")
                .and_then(sensor_timeline_range)
                .is_none(),
            "a store without sensor-time rows must not count as loaded data"
        );
        assert!(source_recording(&other, "source").is_none());
    }

    #[test]
    fn viewer_store_ids_unescape_application_ids() {
        let recording = ViewerRecording {
            store_id: "Recording:source\\:variant:recording".into(),
            ..ViewerRecording::default()
        };
        let state = GetStateResponse {
            recordings: vec![recording],
            ..GetStateResponse::default()
        };
        assert!(source_recording(&state, "source:variant").is_some());
        assert!(source_recording(&state, "source").is_none());
        assert!(source_recording(&state, "variant").is_none());
    }

    #[test]
    fn viewer_control_endpoint_is_typed_local_and_explicit() {
        for endpoint in ["http://127.0.0.1:9876", "http://[::1]:9876"] {
            assert!(local_endpoint(endpoint).is_ok(), "{endpoint}");
        }
        for endpoint in [
            "http://127.0.0.1:0",
            "http://127.0.0.1",
            "http://example.com:9876",
            "https://127.0.0.1:9876",
            "http://127.0.0.1:9876/other",
            "http://127.0.0.1:9876@evil.example:80",
        ] {
            assert!(local_endpoint(endpoint).is_err(), "{endpoint}");
        }
    }

    #[test]
    fn viewer_control_retries_loading_or_unavailable_but_not_incompatible_protocols() {
        assert!(ControlError::NotLoaded.is_retryable());
        assert!(ControlError::Rpc(tonic::Status::unavailable("starting")).is_retryable());
        assert!(!ControlError::WrongSource.is_retryable());
        assert!(!ControlError::InvalidAcknowledgement.is_retryable());
        assert!(!ControlError::Rpc(tonic::Status::unimplemented("not supported")).is_retryable());
    }

    struct TestRetryClock {
        now: Instant,
        sleeps: Vec<Duration>,
    }

    impl TestRetryClock {
        fn new() -> Self {
            Self {
                now: Instant::now(),
                sleeps: Vec::new(),
            }
        }
    }

    impl RetryClock for TestRetryClock {
        fn now(&self) -> Instant {
            self.now
        }

        fn sleep(&mut self, duration: Duration) {
            self.sleeps.push(duration);
            self.now += duration;
        }
    }

    #[test]
    fn viewer_control_retries_typed_timeouts_without_retrying_wrong_source() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut timeout = Some(runtime.block_on(async {
            tokio::time::timeout(Duration::ZERO, std::future::pending::<()>())
                .await
                .unwrap_err()
        }));
        let policy = RetryPolicy::new(
            Duration::from_secs(1),
            Duration::from_millis(25),
            Duration::from_millis(100),
        );
        let mut clock = TestRetryClock::new();
        let mut attempts = 0;
        let result = retry_loading_with_clock(policy, &mut clock, || {
            attempts += 1;
            match timeout.take() {
                Some(error) => Err(ControlError::Timeout(error)),
                None => Ok(42),
            }
        });
        assert_eq!(result.unwrap(), 42);
        assert_eq!(attempts, 2);
        assert_eq!(clock.sleeps, vec![Duration::from_millis(25)]);
        attempts = 0;
        let mut clock = TestRetryClock::new();
        let result = retry_loading_with_clock(policy, &mut clock, || {
            attempts += 1;
            Err::<(), _>(ControlError::WrongSource)
        });
        assert!(matches!(result, Err(ControlError::WrongSource)));
        assert_eq!(attempts, 1);
        assert!(clock.sleeps.is_empty());
        let mut clock = TestRetryClock::new();
        assert!(matches!(
            retry_loading_with_clock(
                RetryPolicy::new(
                    Duration::ZERO,
                    Duration::from_millis(25),
                    Duration::from_millis(100),
                ),
                &mut clock,
                || Err::<(), _>(ControlError::NotLoaded),
            ),
            Err(ControlError::NotLoaded)
        ));
        assert!(clock.sleeps.is_empty());
    }

    #[test]
    fn viewer_control_backoff_is_bounded_by_the_retry_deadline() {
        let policy = RetryPolicy::new(
            Duration::from_millis(120),
            Duration::from_millis(25),
            Duration::from_millis(100),
        );
        let mut clock = TestRetryClock::new();
        let mut attempts = 0;
        let result = retry_loading_with_clock(policy, &mut clock, || {
            attempts += 1;
            Err::<(), _>(ControlError::NotLoaded)
        });
        assert!(matches!(result, Err(ControlError::NotLoaded)));
        assert_eq!(attempts, 4);
        assert_eq!(
            clock.sleeps,
            vec![
                Duration::from_millis(25),
                Duration::from_millis(50),
                Duration::from_millis(45),
            ]
        );
        assert_eq!(
            clock.sleeps.iter().copied().sum::<Duration>(),
            Duration::from_millis(120)
        );
    }
}
