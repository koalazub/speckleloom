use std::{
    fmt,
    net::IpAddr,
    path::Path,
    time::{Duration, Instant},
};

use re_protos::{
    common::v1alpha1::{TimeType, Timeline, TimelineTime},
    sdk_comms::v1alpha1::{
        GetViewerStateRequest, GetViewerStateResponse, SetTimeCursorRequest,
        viewer_control_service_client::ViewerControlServiceClient,
    },
};
use tonic::transport::{Channel, Endpoint, Uri};

pub const SENSOR_TIMELINE: &str = "sensor_time";
pub const SENSOR_MICROSECONDS: &str = "sensor_time_us";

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

fn retry_loading<T>(
    budget: Duration,
    mut request: impl FnMut() -> Result<T, ControlError>,
) -> Result<T, ControlError> {
    let deadline = Instant::now() + budget;
    loop {
        match request() {
            Err(error) if error.is_retryable() && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            result => return result,
        }
    }
}

fn local_endpoint(raw: &str) -> Result<Uri, ControlError> {
    let uri = raw
        .parse::<Uri>()
        .map_err(|_| ControlError::InvalidEndpoint)?;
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
    runtime: tokio::runtime::Runtime,
    client: ViewerControlServiceClient<Channel>,
}

impl ViewerConnection {
    pub fn connect(endpoint: &str) -> Result<Self, ControlError> {
        let endpoint = local_endpoint(endpoint)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(ControlError::Runtime)?;
        let channel = runtime
            .block_on(
                Endpoint::from(endpoint)
                    .connect_timeout(Duration::from_secs(2))
                    .connect(),
            )
            .map_err(ControlError::Transport)?;
        Ok(Self {
            runtime,
            client: ViewerControlServiceClient::new(channel),
        })
    }

    pub fn state(&mut self) -> Result<GetViewerStateResponse, ControlError> {
        self.runtime
            .block_on(async {
                tokio::time::timeout(
                    Duration::from_secs(2),
                    self.client.get_viewer_state(GetViewerStateRequest {}),
                )
                .await
            })
            .map_err(ControlError::Timeout)?
            .map(|response| response.into_inner())
            .map_err(ControlError::Rpc)
    }

    pub fn seek_source_when_ready(
        &mut self,
        source: &Path,
        cursor: PlaybackCursor,
    ) -> Result<(), ControlError> {
        retry_loading(Duration::from_secs(10), || self.seek_source(source, cursor))
    }

    pub fn seek_source(
        &mut self,
        source: &Path,
        cursor: PlaybackCursor,
    ) -> Result<(), ControlError> {
        let application_id =
            super::importer::source_application_id(source).map_err(ControlError::Source)?;
        let state = self.state()?;
        if state.active_store_id.is_none() {
            return Err(ControlError::NotLoaded);
        }
        let active = state
            .active_store_id
            .as_ref()
            .filter(|store| {
                store
                    .application_id
                    .as_ref()
                    .is_some_and(|id| id.id == application_id)
            })
            .ok_or(ControlError::WrongSource)?;
        let recording = state
            .recordings
            .iter()
            .find(|recording| recording.store_id.as_ref() == Some(active))
            .ok_or(ControlError::NotLoaded)?;
        let sensor_time_ns = cursor
            .sensor_time_us
            .checked_mul(1000)
            .and_then(|time| i64::try_from(time).ok())
            .ok_or(ControlError::InvalidTime)?;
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
        let response = self
            .runtime
            .block_on(async {
                tokio::time::timeout(
                    Duration::from_secs(2),
                    self.client.set_time_cursor(SetTimeCursorRequest {
                        store_id: Some(active.clone()),
                        timeline: Some(Timeline {
                            name: SENSOR_TIMELINE.into(),
                        }),
                        time: Some(TimelineTime {
                            time: sensor_time_ns,
                        }),
                        play: cursor.playing,
                    }),
                )
                .await
            })
            .map_err(ControlError::Timeout)?
            .map_err(ControlError::Rpc)?
            .into_inner();
        if response.store_id.as_ref() != Some(active)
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
        let mut attempts = 0;
        let result = retry_loading(Duration::from_secs(1), || {
            attempts += 1;
            match timeout.take() {
                Some(error) => Err(ControlError::Timeout(error)),
                None => Ok(42),
            }
        });
        assert_eq!(result.unwrap(), 42);
        assert_eq!(attempts, 2);
        attempts = 0;
        let result = retry_loading(Duration::from_secs(1), || {
            attempts += 1;
            Err::<(), _>(ControlError::WrongSource)
        });
        assert!(matches!(result, Err(ControlError::WrongSource)));
        assert_eq!(attempts, 1);
        assert!(matches!(
            retry_loading(Duration::ZERO, || Err::<(), _>(ControlError::NotLoaded)),
            Err(ControlError::NotLoaded)
        ));
    }
}
