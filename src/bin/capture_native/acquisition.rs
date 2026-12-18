use std::{
    sync::{Arc, Mutex},
    thread,
};

use native_acquisition::{
    AcceptedBatch, AcquisitionCounters, AcquisitionFailure, AcquisitionFailureKind, BatchRejection,
    BatchRoutingState, ChannelFailureTransition, PiezoBatchSink, PiezoStatus, RecordEpoch,
    RecordingBatchSink, RerunSubmission, route_piezo_batch, route_recording_batch,
};
use native_camera::{
    NativeAcquisitionError, NativeCameraRead, NativeRawMembership, NativeRawRecordingEpoch,
};
use native_piezo::PiezoReader;
use native_stream_types::{NativeBatch, PiezoBatch};

use crate::diagnostic_category::DiagnosticCategory;

use super::{
    hot_pixel::HotPixelRuntime,
    native_rerun,
    output::OutputBus,
    preview::{LatestSlot, PreviewInput, PreviewSettings, update_preview_slot},
    recorder_queue::RecorderQueue,
    runtime::{RecordingRuntime, recording_membership},
    state::{AcquisitionStats, StreamStats, publish_recording_failure},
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

fn acquisition_counters(acquisition: &AcquisitionStats) -> AcquisitionCounters {
    AcquisitionCounters {
        sensor_clock_us: acquisition.sensor_clock_us,
        first_sensor_clock_us: acquisition.first_sensor_clock_us,
        total_events: acquisition.total_events,
        positive_events: acquisition.positive_events,
        negative_events: acquisition.negative_events,
        backlog: acquisition.backlog,
        dropped_packets: acquisition.dropped_packets,
        dropped_packets_available: acquisition.dropped_packets_available,
        driver_status_available: acquisition.driver_status_available,
        delivery_latency_ms_bits: acquisition.delivery_latency_ms.to_bits(),
    }
}

fn apply_accepted_batch_stats(
    status: &mut StreamStats,
    batch: &NativeBatch,
    accepted: AcceptedBatch,
    counters: AcquisitionCounters,
) {
    let mut newest_event_us = None;
    for event in &batch.events {
        newest_event_us =
            Some(newest_event_us.map_or(event.t_us, |current: u64| current.max(event.t_us)));
        status
            .acquisition
            .rate_window
            .observe_event(event.t_us, event.on);
    }
    let latest_sensor_clock_us = newest_event_us.map_or(batch.sensor_clock_us, |newest| {
        batch.sensor_clock_us.max(newest)
    });
    status
        .acquisition
        .rate_window
        .advance_to(latest_sensor_clock_us);
    let rates = status.acquisition.rate_window.rates();
    let acquisition = &mut status.acquisition;
    acquisition.sensor_clock_us = counters.sensor_clock_us;
    acquisition.first_sensor_clock_us = counters.first_sensor_clock_us;
    acquisition.total_events = counters.total_events;
    acquisition.positive_events = counters.positive_events;
    acquisition.negative_events = counters.negative_events;
    acquisition.session_events = acquisition
        .session_events
        .saturating_add(accepted.event_count);
    acquisition.session_positive_events = acquisition
        .session_positive_events
        .saturating_add(accepted.positive_events);
    acquisition.session_negative_events = acquisition
        .session_negative_events
        .saturating_add(accepted.negative_events);
    acquisition.total_rate_hz = rates.total_hz;
    acquisition.positive_rate_hz = rates.positive_hz;
    acquisition.negative_rate_hz = rates.negative_hz;
    acquisition.backlog = counters.backlog;
    acquisition.dropped_packets = counters.dropped_packets;
    acquisition.dropped_packets_available = counters.dropped_packets_available;
    acquisition.driver_status_available = counters.driver_status_available;
    acquisition.delivery_latency_ms = counters.delivery_latency_ms();
}

fn batch_rejection_failure(rejection: BatchRejection) -> CameraReadFailure {
    match rejection {
        BatchRejection::InvalidBatch { limit, .. } => {
            CameraReadFailure::decode(format!("camera batch exceeded the {limit}-event contract"))
        }
        BatchRejection::ClockRegression {
            previous_us,
            current_us,
        } => CameraReadFailure::decode(format!(
            "sensor clock regressed from {previous_us} to {current_us} microseconds"
        )),
    }
}

fn publish_channel_failure(bus: &OutputBus, failure: &ChannelFailureTransition) {
    publish_recording_failure(
        bus,
        DiagnosticCategory::from_wire(failure.category.as_str()),
        &failure.message,
    );
}

struct RecorderQueueSink<'a> {
    queue: &'a RecorderQueue,
}

impl RecordingBatchSink<NativeBatch> for RecorderQueueSink<'_> {
    fn admit_recording_batch(&mut self, batch: &Arc<NativeBatch>) -> Result<(), String> {
        self.queue.push_batch(Arc::clone(batch))
    }

    fn take_unreported_admission_failure(&mut self) -> Option<String> {
        self.queue.take_unreported_failure()
    }
}

impl PiezoBatchSink for RecorderQueueSink<'_> {
    fn admit_raw_piezo(
        &mut self,
        epoch: RecordEpoch,
        batch: &Arc<PiezoBatch>,
    ) -> Result<(), String> {
        self.queue.push_raw_piezo(
            NativeRawRecordingEpoch::from_sequence(epoch.sequence()),
            Arc::clone(batch),
        )
    }

    fn admit_derived_piezo(&mut self, batch: &Arc<PiezoBatch>) -> Result<(), String> {
        self.queue.push_piezo(Arc::clone(batch))
    }

    fn report_raw_piezo_fatal(&mut self, message: String) {
        self.queue.request_raw_fatal_failure(message);
    }

    fn take_unreported_admission_failure(&mut self) -> Option<String> {
        self.queue.take_unreported_failure()
    }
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
        let preview_paused = self.preview_settings.paused;
        let last_diagnostic_clock_us = *self.last_diagnostic_clock_us;
        let (accepted, routed_diagnostic_clock_us) = {
            let mut status = self
                .stats
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut routing = BatchRoutingState::new(
                acquisition_counters(&status.acquisition),
                last_diagnostic_clock_us,
            );
            let accepted = match routing.route(batch.as_ref(), preview_paused) {
                Ok(accepted) => accepted,
                Err(rejection) => return Err(batch_rejection_failure(rejection)),
            };
            apply_accepted_batch_stats(&mut status, &batch, accepted, routing.counters());
            (accepted, routing.last_diagnostic_clock_us())
        };
        *self.last_diagnostic_clock_us = routed_diagnostic_clock_us;
        self.hot_pixel.observe(&batch);
        if accepted.preview_routed {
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
        if accepted.diagnostics_requested {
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
    let mut queue = RecorderQueueSink {
        queue: recorder_queue,
    };
    let outcome = route_recording_batch(
        recording.core_mut(),
        recording_membership(membership),
        batch,
        &mut queue,
    );
    if let Some(failure) = outcome.failure_publication() {
        publish_channel_failure(bus, failure);
    }
    match outcome.rerun {
        RerunSubmission::Submit => {
            if let Some(session) = session {
                session.submit(Arc::clone(batch));
            }
        }
        RerunSubmission::Skip => {}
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
        let mut queue = RecorderQueueSink {
            queue: recorder_queue,
        };
        let outcome = route_piezo_batch(recording.core_mut(), &batch, &mut queue);
        if let Some(failure) = outcome.failure_publication() {
            publish_channel_failure(bus, failure);
        }
        match outcome.rerun {
            RerunSubmission::Submit => {
                if let Some(session) = rerun {
                    session.submit_piezo(Arc::clone(&batch));
                }
            }
            RerunSubmission::Skip => {}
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
    let phase = reader.phase();
    let mut state = stats
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    state.piezo.samples_received = state.piezo.samples_received.saturating_add(received);
    let update = PiezoStatus::transition(
        state.piezo.phase,
        state.piezo.port.as_deref(),
        state.piezo.message.as_deref(),
        &phase,
    );
    let status_changed = update.changed;
    state.piezo.phase = update.status.phase;
    state.piezo.port = update.status.port;
    state.piezo.message = update.status.message;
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
