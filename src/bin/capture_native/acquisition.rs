use std::{
    sync::{Arc, Mutex},
    thread,
};

use capture_protocol_core::wire;
use native_acquisition::{AcquisitionFailure, AcquisitionFailureKind, DIAGNOSTIC_INTERVAL_US};
use native_camera::{NativeAcquisitionError, NativeCameraRead, NativeRawMembership};
use native_piezo::{PiezoPhase, PiezoReader};
use native_stream_types::{MAX_NATIVE_BATCH_EVENTS, NativeBatch, PiezoBatch};

use crate::diagnostic_category::DiagnosticCategory;

use super::{
    hot_pixel::HotPixelRuntime,
    native_rerun,
    output::OutputBus,
    preview::{LatestSlot, PreviewInput, PreviewSettings, update_preview_slot},
    recorder_queue::RecorderQueue,
    runtime::RecordingRuntime,
    state::{StreamStats, publish_recording_failure, record_batch_stats},
};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum CameraReadProgress {
    Continue,
    Finished,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct CameraReadFailure {
    pub(super) category: DiagnosticCategory,
    pub(super) message: String,
}

impl CameraReadFailure {
    fn decode(message: String) -> Self {
        Self {
            category: DiagnosticCategory::CameraDecode,
            message,
        }
    }
}

pub(super) fn acquisition_category(error: &NativeAcquisitionError) -> DiagnosticCategory {
    let kind = match error {
        NativeAcquisitionError::Driver { .. } => AcquisitionFailureKind::Driver,
        NativeAcquisitionError::TransportOverflow => AcquisitionFailureKind::TransportOverflow,
        NativeAcquisitionError::PacketExceedsDriverBuffer { .. } => {
            AcquisitionFailureKind::PacketExceedsDriverBuffer
        }
        NativeAcquisitionError::PacketUnaligned { .. } => AcquisitionFailureKind::PacketUnaligned,
        NativeAcquisitionError::ConversionExceededBatchLimit => {
            AcquisitionFailureKind::ConversionExceededBatchLimit
        }
        NativeAcquisitionError::DecodedQueueOverflow { .. } => {
            AcquisitionFailureKind::DecodedQueueOverflow
        }
        NativeAcquisitionError::Configuration(_) => AcquisitionFailureKind::Configuration,
    };
    DiagnosticCategory::from_wire(AcquisitionFailure::new(kind, "").category().as_str())
}

pub(super) struct CameraReadPipeline<'a> {
    pub(super) stats: &'a Arc<Mutex<StreamStats>>,
    pub(super) bus: &'a Arc<OutputBus>,
    pub(super) preview_slot: &'a LatestSlot<PreviewInput>,
    pub(super) preview_settings: &'a PreviewSettings,
    pub(super) rerun: Option<&'a native_rerun::NativeRerun>,
    pub(super) recorder_queue: &'a RecorderQueue,
    pub(super) recording: &'a mut RecordingRuntime,
    pub(super) last_diagnostic_clock_us: &'a mut u64,
    pub(super) hot_pixel: &'a mut HotPixelRuntime,
}

impl CameraReadPipeline<'_> {
    pub(super) fn route(
        &mut self,
        read: Result<NativeCameraRead, NativeAcquisitionError>,
    ) -> Result<CameraReadProgress, CameraReadFailure> {
        let (batch, membership) = match read {
            Ok(NativeCameraRead::Wake) => return Ok(CameraReadProgress::Continue),
            Ok(NativeCameraRead::Finished) => return Ok(CameraReadProgress::Finished),
            Ok(NativeCameraRead::Batch(batch)) => (batch, None),
            Ok(NativeCameraRead::Recorded(recorded)) => {
                (recorded.batch, Some(recorded.raw_membership))
            }
            Err(error) => {
                return Err(CameraReadFailure {
                    category: acquisition_category(&error),
                    message: format!("camera read failed: {error}"),
                });
            }
        };
        if batch.events.len() > MAX_NATIVE_BATCH_EVENTS {
            return Err(CameraReadFailure::decode(format!(
                "camera batch exceeded the {}-event contract",
                MAX_NATIVE_BATCH_EVENTS
            )));
        }
        {
            let mut status = self
                .stats
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if status.acquisition.first_sensor_clock_us.is_some()
                && batch.sensor_clock_us < status.acquisition.sensor_clock_us
            {
                return Err(CameraReadFailure::decode(format!(
                    "sensor clock regressed from {} to {} microseconds",
                    status.acquisition.sensor_clock_us, batch.sensor_clock_us
                )));
            }
            record_batch_stats(&mut status, &batch);
        }
        self.hot_pixel.observe(&batch);
        if !self.preview_settings.paused {
            update_preview_slot(
                self.preview_slot,
                self.stats,
                self.bus,
                self.preview_settings,
                Some(Arc::clone(&batch)),
            );
        }
        route_recorded_native_batch(
            &batch,
            membership,
            self.rerun,
            self.recorder_queue,
            self.recording,
            self.bus,
        );
        if batch
            .sensor_clock_us
            .saturating_sub(*self.last_diagnostic_clock_us)
            >= DIAGNOSTIC_INTERVAL_US
        {
            *self.last_diagnostic_clock_us = batch.sensor_clock_us;
            self.bus.request_diagnostics();
        }
        Ok(CameraReadProgress::Continue)
    }
}

#[cfg(test)]
pub(super) struct CameraReadRouter<'a> {
    pub(super) stats: &'a Arc<Mutex<StreamStats>>,
    pub(super) bus: &'a Arc<OutputBus>,
    pub(super) preview_slot: &'a LatestSlot<PreviewInput>,
    pub(super) preview_settings: &'a PreviewSettings,
    pub(super) rerun: Option<&'a native_rerun::NativeRerun>,
    pub(super) recorder_queue: &'a RecorderQueue,
    pub(super) recording_requested: &'a mut bool,
    pub(super) last_diagnostic_clock_us: &'a mut u64,
    pub(super) hot_pixel: &'a mut Option<native_camera::HotPixelDetector>,
}

#[cfg(test)]
impl CameraReadRouter<'_> {
    pub(super) fn route(
        &mut self,
        read: Result<NativeCameraRead, NativeAcquisitionError>,
    ) -> Result<CameraReadProgress, CameraReadFailure> {
        let mut recording = RecordingRuntime::default();
        if *self.recording_requested {
            recording.activate_request();
        }
        let mut hot_pixel =
            HotPixelRuntime::new(capture_protocol_core::HotPixelProfileState::Legacy).unwrap();
        let result = CameraReadPipeline {
            stats: self.stats,
            bus: self.bus,
            preview_slot: self.preview_slot,
            preview_settings: self.preview_settings,
            rerun: self.rerun,
            recorder_queue: self.recorder_queue,
            recording: &mut recording,
            last_diagnostic_clock_us: self.last_diagnostic_clock_us,
            hot_pixel: &mut hot_pixel,
        }
        .route(read);
        *self.recording_requested = recording.is_requested();
        let _ = &self.hot_pixel;
        result
    }
}

#[cfg(test)]
pub(super) fn route_native_batch(
    batch: &Arc<NativeBatch>,
    session: Option<&native_rerun::NativeRerun>,
    recorder_queue: &RecorderQueue,
    recording: &mut RecordingRuntime,
    bus: &OutputBus,
) {
    route_recorded_native_batch(batch, None, session, recorder_queue, recording, bus);
}

fn route_recorded_native_batch(
    batch: &Arc<NativeBatch>,
    membership: Option<NativeRawMembership>,
    session: Option<&native_rerun::NativeRerun>,
    recorder_queue: &RecorderQueue,
    recording: &mut RecordingRuntime,
    bus: &OutputBus,
) {
    if recording.accepts_membership(membership)
        && recorder_queue.push_batch(Arc::clone(batch)).is_err()
    {
        recording.deactivate_request();
        if let Some(error) = recorder_queue.take_unreported_failure() {
            publish_recording_failure(bus, DiagnosticCategory::RecordingOverflow, &error);
        }
    }
    if let Some(session) = session {
        session.submit(Arc::clone(batch));
    }
}

pub(super) fn drain_piezo(
    reader: &PiezoReader,
    receiver: &std::sync::mpsc::Receiver<PiezoBatch>,
    recorder_queue: &RecorderQueue,
    recording: &mut RecordingRuntime,
    rerun: Option<&native_rerun::NativeRerun>,
    stats: &Arc<Mutex<StreamStats>>,
    bus: &OutputBus,
) {
    let mut latest: Option<Arc<PiezoBatch>> = None;
    let mut received: u64 = 0;
    while let Ok(batch) = receiver.try_recv() {
        received = received.saturating_add(batch.samples.len() as u64);
        let batch = Arc::new(batch);
        if let Some(epoch) = recording.active_raw_epoch() {
            if let Err(error) = recorder_queue.push_raw_piezo(epoch, Arc::clone(&batch)) {
                recorder_queue.request_raw_fatal_failure(error.clone());
                publish_recording_failure(bus, DiagnosticCategory::PiezoSpool, &error);
            }
        } else if recording.is_requested() && recorder_queue.push_piezo(Arc::clone(&batch)).is_err()
        {
            recording.deactivate_request();
            if let Some(error) = recorder_queue.take_unreported_failure() {
                publish_recording_failure(bus, DiagnosticCategory::RecordingOverflow, &error);
            }
        }
        if let Some(session) = rerun {
            session.submit_piezo(Arc::clone(&batch));
        }
        latest = Some(batch);
    }
    if let Some(batch) = latest {
        match capture_protocol_core::encode_piezo_batch(&batch) {
            Ok(packet) => {
                bus.publish_piezo(packet);
            }
            Err(error) => super::output::publish_error(
                bus,
                DiagnosticCategory::Piezo,
                &format!("cannot encode piezo preview batch: {error}"),
            ),
        }
    }
    let mut state = stats
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let previous_phase = state.piezo.phase;
    let previous_port = state.piezo.port.clone();
    let previous_message = state.piezo.message.clone();
    state.piezo.samples_received = state.piezo.samples_received.saturating_add(received);
    match reader.phase() {
        PiezoPhase::Absent => {
            state.piezo.phase = wire::PiezoPhase::Absent;
            state.piezo.port = None;
            state.piezo.message = None;
        }
        PiezoPhase::Connecting { port } => {
            state.piezo.phase = wire::PiezoPhase::Connecting;
            state.piezo.port = Some(port);
            state.piezo.message = None;
        }
        PiezoPhase::Streaming { port } => {
            state.piezo.phase = wire::PiezoPhase::Streaming;
            state.piezo.port = Some(port);
            state.piezo.message = None;
        }
        PiezoPhase::Failed { port, message } => {
            state.piezo.phase = wire::PiezoPhase::Failed;
            state.piezo.port = Some(port);
            state.piezo.message = Some(message);
        }
    }
    let status_changed = state.piezo.phase != previous_phase
        || state.piezo.port != previous_port
        || state.piezo.message != previous_message;
    drop(state);
    if status_changed {
        bus.force_diagnostics();
    }
}

pub(super) struct CaptureWorkers {
    pub(super) preview_input: Arc<LatestSlot<PreviewInput>>,
    pub(super) recording_input: Arc<RecorderQueue>,
    pub(super) preview: Option<thread::JoinHandle<()>>,
    pub(super) recording: Option<thread::JoinHandle<()>>,
}

impl CaptureWorkers {
    pub(super) fn finish(&mut self, error: Option<String>) -> Result<(), String> {
        self.preview_input.close();
        self.recording_input.close_for_shutdown(error);
        let preview_failed = self
            .preview
            .take()
            .is_some_and(|worker| worker.join().is_err());
        let recording_failed = self
            .recording
            .take()
            .is_some_and(|worker| worker.join().is_err());
        match (preview_failed, recording_failed) {
            (_, true) => Err("native recording bridge panicked during cleanup".into()),
            (true, false) => Err("native preview worker panicked during cleanup".into()),
            (false, false) => Ok(()),
        }
    }
}

impl Drop for CaptureWorkers {
    fn drop(&mut self) {
        if self.preview.is_some() || self.recording.is_some() {
            let _ = super::native_cleanup_owner::begin_cleanup();
            let _ = self.finish(Some(
                "capture workers dropped before explicit cleanup".into(),
            ));
        }
    }
}
