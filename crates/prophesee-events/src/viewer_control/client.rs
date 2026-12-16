use std::time::Duration;

use re_protos::viewer_control::v1alpha1::{
    GetStateRequest, GetStateResponse, SetTimeCursorRequest, SetTimeCursorResponse,
    ViewerControlOp, ViewerControlRequest,
    viewer_control_service_client::ViewerControlServiceClient,
};
use tonic::transport::{Channel, Endpoint};

use super::{ControlError, SENSOR_TIMELINE, local_endpoint};

pub(super) struct ViewerClient {
    runtime: tokio::runtime::Runtime,
    service: ViewerControlServiceClient<Channel>,
}

impl ViewerClient {
    pub(super) fn connect(endpoint: &str) -> Result<Self, ControlError> {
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
            service: ViewerControlServiceClient::new(channel),
        })
    }

    pub(super) fn state(&mut self) -> Result<GetStateResponse, ControlError> {
        let response = self
            .runtime
            .block_on(async {
                tokio::time::timeout(
                    Duration::from_secs(2),
                    self.service
                        .viewer_control(ViewerControlRequest::from(GetStateRequest {})),
                )
                .await
            })
            .map_err(ControlError::Timeout)?
            .map_err(ControlError::Rpc)?
            .into_inner();
        GetStateRequest::from_envelope(response)
            .map_err(|error| ControlError::Rpc(tonic::Status::internal(error.to_string())))
    }

    fn seek(
        &mut self,
        request: SetTimeCursorRequest,
    ) -> Result<SetTimeCursorResponse, ControlError> {
        let response = self
            .runtime
            .block_on(async {
                tokio::time::timeout(
                    Duration::from_secs(2),
                    self.service
                        .viewer_control(ViewerControlRequest::from(request)),
                )
                .await
            })
            .map_err(ControlError::Timeout)?
            .map_err(ControlError::Rpc)?
            .into_inner();
        SetTimeCursorRequest::from_envelope(response)
            .map_err(|error| ControlError::Rpc(tonic::Status::internal(error.to_string())))
    }

    pub(super) fn seek_with_timeline(
        &mut self,
        store_id: String,
        sensor_time_ns: i64,
        playing: bool,
    ) -> Result<SetTimeCursorResponse, ControlError> {
        use re_protos::common::v1alpha1::{Timeline, TimelineTime};
        use re_protos::viewer_control::v1alpha1::PlayState;
        let play_state = if playing {
            PlayState::Playing
        } else {
            PlayState::Paused
        };
        self.seek(SetTimeCursorRequest {
            store_id: Some(store_id),
            timeline: Some(Timeline {
                name: SENSOR_TIMELINE.into(),
            }),
            time: Some(TimelineTime {
                time: sensor_time_ns,
            }),
            play_state: Some(play_state as i32),
        })
    }
}
