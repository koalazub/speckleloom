#[cfg(test)]
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::diagnostic_category::DiagnosticCategory;
use native_stream_types::SensorGeometry;
use prophesee_events::signals::SignalConfig;

use super::{
    control::WorkerCommand,
    native_rerun,
    output::{OutputBus, publish_error},
    state::{StreamStats, reset_visualization_snapshot, update_visualization_snapshot},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ViewerDeployment {
    OwnedViewer,
    #[cfg(test)]
    Headless,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RerunStartRequest {
    Stream,
    #[cfg(test)]
    Record(PathBuf),
}

impl RerunStartRequest {
    fn session_kind(
        &self,
        deployment: ViewerDeployment,
    ) -> Result<native_rerun::SessionKind, String> {
        match (self, deployment) {
            (Self::Stream, ViewerDeployment::OwnedViewer) => {
                Ok(native_rerun::SessionKind::Streaming {
                    sink: native_rerun::StreamSink::Viewer,
                })
            }
            #[cfg(test)]
            (Self::Record(path), _) => {
                Ok(native_rerun::SessionKind::Recording { path: path.clone() })
            }
            #[cfg(test)]
            (Self::Stream, ViewerDeployment::Headless) => {
                Err("live Rerun streaming requires the owned Rerun viewer".into())
            }
        }
    }

    fn failure_kind(&self) -> native_rerun::SessionKind {
        match self {
            Self::Stream => native_rerun::SessionKind::Streaming {
                sink: native_rerun::StreamSink::Viewer,
            },
            #[cfg(test)]
            Self::Record(path) => native_rerun::SessionKind::Recording { path: path.clone() },
        }
    }
}

pub(super) struct NativeRerunLifecycle {
    viewer: ViewerDeployment,
    pub(super) session: Option<native_rerun::NativeRerun>,
    pub(super) pending_start: Option<RerunStartRequest>,
    reported_failure_generation: Option<u64>,
    pub(super) wake: super::SessionWake,
    pub(super) target_fps: u16,
    signal: SignalConfig,
}

impl NativeRerunLifecycle {
    #[cfg(test)]
    pub(super) fn new(viewer: ViewerDeployment) -> Self {
        Self::with_signal_config(viewer, SignalConfig::DEFAULT)
    }

    pub(super) fn with_signal_config(viewer: ViewerDeployment, signal: SignalConfig) -> Self {
        Self {
            viewer,
            session: None,
            pending_start: None,
            reported_failure_generation: None,
            wake: Arc::new(|| {}),
            target_fps: 120,
            signal,
        }
    }

    pub(super) fn start(
        &mut self,
        request: RerunStartRequest,
        geometry: SensorGeometry,
        stats: &Arc<Mutex<StreamStats>>,
        bus: &OutputBus,
    ) {
        let started = request
            .session_kind(self.viewer)
            .and_then(|kind| match kind {
                native_rerun::SessionKind::Streaming { .. } => {
                    native_rerun::NativeRerun::start_streaming_with_wake(
                        geometry.width(),
                        geometry.height(),
                        self.signal,
                        Arc::clone(&self.wake),
                    )
                }
                native_rerun::SessionKind::Recording { path } => {
                    native_rerun::NativeRerun::start_recording_with_wake(
                        path,
                        geometry.width(),
                        geometry.height(),
                        self.signal,
                        Arc::clone(&self.wake),
                    )
                }
            });
        match started {
            Ok(session) => {
                session.set_target_fps(self.target_fps);
                update_visualization_snapshot(stats, bus, &session.snapshot());
                self.session = Some(session);
            }
            Err(error) => {
                let failure = native_rerun::Snapshot {
                    generation: 0,
                    phase: native_rerun::Phase::Failed,
                    session_kind: request.failure_kind(),
                    recording_state: native_rerun::RecordingState::Failed,
                    sampled_events: 0,
                    skipped_batches: 0,
                    queue_bytes: 0,
                    error: Some(error.clone()),
                };
                update_visualization_snapshot(stats, bus, &failure);
                publish_error(bus, DiagnosticCategory::Visualization, &error);
            }
        }
    }

    pub(super) fn poll(
        &mut self,
        geometry: SensorGeometry,
        stats: &Arc<Mutex<StreamStats>>,
        bus: &OutputBus,
    ) {
        if let Some(session) = self.session.as_ref() {
            let snapshot = session.snapshot();
            update_visualization_snapshot(stats, bus, &snapshot);
            if snapshot.phase == native_rerun::Phase::Failed
                && self.reported_failure_generation != Some(snapshot.generation)
            {
                self.reported_failure_generation = Some(snapshot.generation);
                publish_error(
                    bus,
                    DiagnosticCategory::Visualization,
                    snapshot
                        .error
                        .as_deref()
                        .unwrap_or("native Rerun session failed"),
                );
            }
            if session.is_finished() {
                let Some(session) = self.session.take() else {
                    return;
                };
                let finished = session.shutdown();
                update_visualization_snapshot(stats, bus, &finished);
                if finished.phase == native_rerun::Phase::Failed
                    && self.reported_failure_generation != Some(finished.generation)
                {
                    self.reported_failure_generation = Some(finished.generation);
                    publish_error(
                        bus,
                        DiagnosticCategory::Visualization,
                        finished
                            .error
                            .as_deref()
                            .unwrap_or("native Rerun session failed"),
                    );
                }
            }
        }
        if self.session.is_none()
            && let Some(request) = self.pending_start.take()
        {
            self.start(request, geometry, stats, bus);
        }
    }
}

pub(super) fn request_rerun_start(
    lifecycle: &mut NativeRerunLifecycle,
    request: RerunStartRequest,
    geometry: SensorGeometry,
    stats: &Arc<Mutex<StreamStats>>,
    bus: &OutputBus,
) {
    if let Some(session) = lifecycle.session.as_ref() {
        if matches!(
            session.snapshot().phase,
            native_rerun::Phase::Disabled | native_rerun::Phase::Failed
        ) {
            lifecycle.pending_start = Some(request);
            session.request_shutdown();
        }
    } else {
        lifecycle.pending_start = None;
        lifecycle.start(request, geometry, stats, bus);
    }
}

pub(super) fn handle_rerun_command(
    lifecycle: &mut NativeRerunLifecycle,
    command: WorkerCommand,
    geometry: SensorGeometry,
    stats: &Arc<Mutex<StreamStats>>,
    bus: &OutputBus,
) {
    match command {
        WorkerCommand::EnableRerun => {
            request_rerun_start(lifecycle, RerunStartRequest::Stream, geometry, stats, bus);
        }
        #[cfg(test)]
        WorkerCommand::RecordRerun(path) => {
            request_rerun_start(
                lifecycle,
                RerunStartRequest::Record(path),
                geometry,
                stats,
                bus,
            );
        }
        WorkerCommand::DisableRerun => {
            lifecycle.pending_start = None;
            if let Some(session) = lifecycle.session.as_ref() {
                session.request_shutdown();
                update_visualization_snapshot(stats, bus, &session.snapshot());
            } else {
                reset_visualization_snapshot(stats, bus);
            }
        }
        _ => publish_error(
            bus,
            DiagnosticCategory::Visualization,
            "unsupported Rerun command reached the Rerun handler",
        ),
    }
}

pub(super) fn reap_native_rerun(
    lifecycle: &mut NativeRerunLifecycle,
    geometry: SensorGeometry,
    stats: &Arc<Mutex<StreamStats>>,
    bus: &OutputBus,
) {
    lifecycle.poll(geometry, stats, bus);
}
