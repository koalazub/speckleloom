use std::sync::Arc;
use std::time::Duration;

use capture_protocol_core::wire;
use native_stream_types::PiezoBatch;

use crate::category::FailureCategory;
use crate::hot_pixel::HotPixelRuntime;
use crate::ports::CapturedBatch;
use crate::preview::{PreviewSettings, ReplaceLatestSlot};
use crate::queue::RecordingQueueCore;
use crate::recording::channel::{ChannelHealth, ChannelHealthState, ChannelId, ChannelRegistry};
use crate::recording::ledger::LosslessLedger;
use crate::recording::mcap::{DerivedMcapPhase, DerivedMcapStats, DerivedOutputFailure};
use crate::recording::raw::{
    RawFinalizeFailure, RawFinalizeFailureKind, RawTrialPhase, RawTrialState,
};
use crate::recording::{
    RecordEpoch, RecordingLifecycle, RecordingRuntimeCore, RecordingStartFailure,
    RecordingStartFailureKind, RecordingStats, validate_recording_destination,
};
use crate::time::MonoTime;

pub const RERUN_QUEUE_BYTES_LIMIT: usize = 16 * 1024 * 1024;
pub const DIAGNOSTIC_INTERVAL_US: u64 = 100_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RerunLifecycle {
    Disabled,
    Connecting,
    Connected,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RerunCommand {
    Enable,
    Disable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisualizationState {
    Disabled,
    Connecting,
    Connected,
    Failed,
}

impl VisualizationState {
    pub fn wire_phase(self) -> wire::VisualizationPhase {
        match self {
            Self::Disabled => wire::VisualizationPhase::Disabled,
            Self::Connecting => wire::VisualizationPhase::Connecting,
            Self::Connected => wire::VisualizationPhase::Connected,
            Self::Failed => wire::VisualizationPhase::Failed,
        }
    }
}

pub struct RerunActor {
    lifecycle: RerunLifecycle,
    target_fps: u16,
    sampled_events: u64,
    skipped_batches: u64,
    queue_bytes: usize,
    error: Option<String>,
    batches: ReplaceLatestSlot<Arc<CapturedBatch>>,
    piezo_pending: Option<Arc<PiezoBatch>>,
}

impl RerunActor {
    pub fn new() -> Self {
        Self {
            lifecycle: RerunLifecycle::Disabled,
            target_fps: 120,
            sampled_events: 0,
            skipped_batches: 0,
            queue_bytes: 0,
            error: None,
            batches: ReplaceLatestSlot::new(RERUN_QUEUE_BYTES_LIMIT),
            piezo_pending: None,
        }
    }

    pub fn lifecycle(&self) -> RerunLifecycle {
        self.lifecycle
    }

    pub fn visualization_state(&self) -> VisualizationState {
        match self.lifecycle {
            RerunLifecycle::Disabled => VisualizationState::Disabled,
            RerunLifecycle::Connecting => VisualizationState::Connecting,
            RerunLifecycle::Connected => VisualizationState::Connected,
            RerunLifecycle::Failed => VisualizationState::Failed,
        }
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn sampled_events(&self) -> u64 {
        self.sampled_events
    }

    pub fn skipped_batches(&self) -> u64 {
        self.skipped_batches
    }

    pub fn queue_bytes(&self) -> usize {
        self.queue_bytes
    }

    pub fn set_target_fps(&mut self, target_fps: u16) {
        self.target_fps = target_fps;
    }

    pub fn target_fps(&self) -> u16 {
        self.target_fps
    }

    pub fn handle_command(&mut self, command: RerunCommand) {
        match command {
            RerunCommand::Enable => {
                self.error = None;
                self.lifecycle = RerunLifecycle::Connecting;
                self.batches = ReplaceLatestSlot::new(RERUN_QUEUE_BYTES_LIMIT);
                self.queue_bytes = 0;
            }
            RerunCommand::Disable => {
                self.lifecycle = RerunLifecycle::Disabled;
                self.batches = ReplaceLatestSlot::new(RERUN_QUEUE_BYTES_LIMIT);
                self.piezo_pending = None;
                self.queue_bytes = 0;
                self.error = None;
            }
        }
    }

    pub fn connected(&mut self) {
        if self.lifecycle == RerunLifecycle::Connecting {
            self.lifecycle = RerunLifecycle::Connected;
        }
    }

    pub fn fail(&mut self, message: impl Into<String>) {
        let message = message.into();
        self.error = Some(message);
        self.lifecycle = RerunLifecycle::Failed;
        self.clear_pending();
    }

    pub fn shutdown(&mut self) {
        self.lifecycle = RerunLifecycle::Disabled;
        self.clear_pending();
    }

    fn clear_pending(&mut self) {
        self.batches.take();
        self.piezo_pending = None;
        self.queue_bytes = 0;
    }

    pub fn submit_batch(&mut self, batch: Arc<CapturedBatch>) {
        if self.lifecycle != RerunLifecycle::Connected {
            return;
        }
        self.sampled_events = self
            .sampled_events
            .saturating_add(batch.events.len() as u64);
        match self.batches.publish(batch) {
            Ok(Some(_)) => {
                self.skipped_batches = self.skipped_batches.saturating_add(1);
                self.refresh_queue_bytes();
            }
            Ok(None) => self.refresh_queue_bytes(),
            Err(_) => {
                self.skipped_batches = self.skipped_batches.saturating_add(1);
                self.refresh_queue_bytes();
            }
        }
    }

    pub fn submit_piezo(&mut self, batch: Arc<PiezoBatch>) {
        if self.lifecycle != RerunLifecycle::Connected {
            return;
        }
        if batch.samples.is_empty() {
            return;
        }
        self.sampled_events = self
            .sampled_events
            .saturating_add(batch.samples.len() as u64);
        if self.piezo_pending.replace(batch).is_some() {
            self.skipped_batches = self.skipped_batches.saturating_add(1);
        }
        self.refresh_queue_bytes();
    }

    pub fn take_batch(&mut self) -> Option<Arc<CapturedBatch>> {
        let batch = self.batches.take();
        self.refresh_queue_bytes();
        batch
    }

    pub fn take_piezo(&mut self) -> Option<Arc<PiezoBatch>> {
        let batch = self.piezo_pending.take();
        self.refresh_queue_bytes();
        batch
    }

    fn refresh_queue_bytes(&mut self) {
        let counts = self.batches.counters();
        self.queue_bytes = counts.pending_bytes.saturating_add(
            self.piezo_pending
                .as_ref()
                .map_or(0, |batch| batch.retained_bytes()),
        );
    }
}

impl Default for RerunActor {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AcquisitionCounters {
    pub sensor_clock_us: u64,
    pub first_sensor_clock_us: Option<u64>,
    pub total_events: u64,
    pub positive_events: u64,
    pub negative_events: u64,
    pub backlog: u32,
    pub dropped_packets: u64,
    pub dropped_packets_available: bool,
    pub driver_status_available: bool,
    pub delivery_latency_ms_bits: u64,
}

impl AcquisitionCounters {
    pub fn delivery_latency_ms(&self) -> f64 {
        f64::from_bits(self.delivery_latency_ms_bits)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BatchRouting {
    RejectedClockRegression {
        previous_us: u64,
        current_us: u64,
    },
    RejectedInvalidBatch,
    Accepted {
        queued_for_recording: bool,
        raw_membership: Option<RecordEpoch>,
        diagnostics_requested: bool,
        preview_routed: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PiezoDrainOutcome {
    Ignored,
    RawQueued { epoch: RecordEpoch, samples: u64 },
    DerivedQueued { samples: u64 },
    RawQueueOverflow { epoch: RecordEpoch },
    DerivedQueueOverflow,
}

pub struct AcquisitionCore {
    runtime: RecordingRuntimeCore,
    stats: RecordingStats,
    queue: RecordingQueueCore,
    channels: ChannelRegistry,
    ledger: LosslessLedger,
    hot_pixel: HotPixelRuntime,
    preview_settings: PreviewSettings,
    rerun: RerunActor,
    counters: AcquisitionCounters,
    last_diagnostic_clock_us: u64,
    diagnostics_requested: u64,
    preview_routed_batches: u64,
}

pub struct RawRecordingCompletion<'a> {
    pub epoch: RecordEpoch,
    pub complete: bool,
    pub blocks_admitted: u64,
    pub blocks_written: u64,
    pub bytes_written: u64,
    pub failure: Option<&'a str>,
    pub now: MonoTime,
}

impl AcquisitionCore {
    pub fn new(hot_pixel: HotPixelRuntime, preview_settings: PreviewSettings) -> Self {
        Self {
            runtime: RecordingRuntimeCore::new(),
            stats: RecordingStats::default(),
            queue: RecordingQueueCore::new(),
            channels: ChannelRegistry::new(),
            ledger: LosslessLedger::new(),
            hot_pixel,
            preview_settings,
            rerun: RerunActor::new(),
            counters: AcquisitionCounters::default(),
            last_diagnostic_clock_us: 0,
            diagnostics_requested: 0,
            preview_routed_batches: 0,
        }
    }

    pub fn runtime(&self) -> &RecordingRuntimeCore {
        &self.runtime
    }

    pub fn runtime_mut(&mut self) -> &mut RecordingRuntimeCore {
        &mut self.runtime
    }

    pub fn stats(&self) -> &RecordingStats {
        &self.stats
    }

    pub fn stats_mut(&mut self) -> &mut RecordingStats {
        &mut self.stats
    }

    pub fn queue(&self) -> &RecordingQueueCore {
        &self.queue
    }

    pub fn queue_mut(&mut self) -> &mut RecordingQueueCore {
        &mut self.queue
    }

    pub fn channels(&self) -> &ChannelRegistry {
        &self.channels
    }

    pub fn channels_mut(&mut self) -> &mut ChannelRegistry {
        &mut self.channels
    }

    pub fn ledger(&self) -> &LosslessLedger {
        &self.ledger
    }

    pub fn ledger_mut(&mut self) -> &mut LosslessLedger {
        &mut self.ledger
    }

    pub fn hot_pixel(&self) -> &HotPixelRuntime {
        &self.hot_pixel
    }

    pub fn hot_pixel_mut(&mut self) -> &mut HotPixelRuntime {
        &mut self.hot_pixel
    }

    pub fn preview_settings(&self) -> &PreviewSettings {
        &self.preview_settings
    }

    pub fn preview_settings_mut(&mut self) -> &mut PreviewSettings {
        &mut self.preview_settings
    }

    pub fn rerun(&self) -> &RerunActor {
        &self.rerun
    }

    pub fn rerun_mut(&mut self) -> &mut RerunActor {
        &mut self.rerun
    }

    pub fn counters(&self) -> AcquisitionCounters {
        self.counters
    }

    pub fn diagnostics_requested(&self) -> u64 {
        self.diagnostics_requested
    }

    pub fn preview_routed_batches(&self) -> u64 {
        self.preview_routed_batches
    }

    pub fn set_preview_paused(&mut self, paused: bool) {
        self.preview_settings.paused = paused;
        self.preview_settings.generation = self.preview_settings.generation.saturating_add(1);
    }

    pub fn begin_raw_recording(
        &mut self,
        recording_path: &str,
        raw_path: &str,
    ) -> Result<RecordEpoch, RecordingStartFailure> {
        validate_recording_destination(recording_path).map_err(|error| {
            RecordingStartFailure::new(RecordingStartFailureKind::Destination, error.to_string())
        })?;
        if self.runtime.raw_is_finalizing() {
            return Err(RecordingStartFailure::new(
                RecordingStartFailureKind::RecordingPhase,
                "raw EVT3 evidence from the previous recording is still finalizing",
            ));
        }
        if self.runtime.raw_is_active() {
            return Err(RecordingStartFailure::new(
                RecordingStartFailureKind::RecordingPhase,
                "a raw EVT3 trial recording is already active",
            ));
        }
        if let Some(error) = self.queue.admission_failure() {
            return Err(RecordingStartFailure::new(
                RecordingStartFailureKind::CaptureAdmission,
                format!("recording is locked after a failed derived event MCAP: {error}"),
            ));
        }
        let epoch = self.runtime.raw_mut().begin();
        self.runtime.activate_request();
        self.stats.raw = RawTrialState::active(raw_path.to_owned());
        self.stats.path = Some(recording_path.to_owned());
        self.stats.clear_failure();
        self.stats.derived = DerivedMcapStats {
            phase: DerivedMcapPhase::Live,
            path: Some(recording_path.to_owned()),
            ..DerivedMcapStats::default()
        };
        self.channels
            .reset_for_new_recording(ChannelId::RawEvidence);
        self.channels
            .reset_for_new_recording(ChannelId::DerivedMcap);
        self.channels.reset_for_new_recording(ChannelId::PiezoSpool);
        self.ledger.begin_trial(epoch);
        Ok(epoch)
    }

    pub fn note_derived_failure(&mut self, failure: DerivedOutputFailure) {
        self.channels.latch_failure(
            ChannelId::DerivedMcap,
            failure.category(),
            failure.message().to_owned(),
        );
        self.stats.note_derived_failure(failure);
    }

    pub fn note_preview_failure(&mut self, message: impl Into<String>) {
        self.channels
            .latch_failure(ChannelId::Preview, FailureCategory::PreviewUpdate, message);
    }

    pub fn note_rerun_failure(&mut self, message: impl Into<String>) {
        let message = message.into();
        self.channels.latch_failure(
            ChannelId::Rerun,
            FailureCategory::Visualization,
            message.clone(),
        );
        self.rerun.fail(message);
    }

    pub fn note_piezo_failure(&mut self, message: impl Into<String>) {
        self.channels
            .latch_failure(ChannelId::PiezoInput, FailureCategory::Piezo, message);
    }

    pub fn record_raw_block_admitted(&mut self, epoch: RecordEpoch, bytes: u64) {
        self.ledger.record_raw_block(epoch, bytes);
    }

    pub fn complete_raw_recording(&mut self, completion: RawRecordingCompletion<'_>) {
        let RawRecordingCompletion {
            epoch,
            complete,
            blocks_admitted,
            blocks_written,
            bytes_written,
            failure,
            now,
        } = completion;
        if self.runtime.active_raw_epoch() == Some(epoch) {
            self.runtime.raw_mut().detach();
            self.runtime.raw_mut().begin_finalization();
        }
        self.runtime.deactivate_request();
        if complete && failure.is_none() {
            let path = self.stats.raw.path().map(str::to_owned).unwrap_or_default();
            self.stats.raw = RawTrialState::Complete {
                path,
                bytes_written,
                blocks_admitted,
                blocks_written,
            };
            self.ledger.mark_raw_complete(epoch);
        } else {
            let message = failure
                .map(str::to_owned)
                .unwrap_or_else(|| "raw EVT3 evidence is incomplete".to_owned());
            let typed = RawFinalizeFailure::new(
                RawFinalizeFailureKind::IncompleteEvidence,
                wire::RecordingOutcome::FailedIncomplete,
                message,
            );
            self.stats.raw.fail_finalization(typed);
            self.channels.latch_failure(
                ChannelId::RawEvidence,
                FailureCategory::RecordingRawFinalize,
                "raw EVT3 evidence is incomplete",
            );
        }
        self.runtime.raw_mut().complete_finalization();
        self.ledger.end_trial();
        let _ = now;
    }

    pub fn complete_derived_recording(
        &mut self,
        epoch: RecordEpoch,
        events_written: u64,
        triggers_written: u64,
        piezo_samples_written: u64,
        bytes_written: u64,
        failed: Option<&str>,
    ) {
        if let Some(message) = failed {
            self.note_derived_failure(DerivedOutputFailure::finish(message));
            return;
        }
        self.stats.derived.phase = DerivedMcapPhase::Complete;
        self.stats.derived.events_written = events_written;
        self.stats.derived.triggers_written = triggers_written;
        self.stats.derived.piezo_samples_written = piezo_samples_written;
        self.stats.derived.bytes_written = bytes_written;
        self.stats.derived.failure = None;
        self.stats.clear_failure();
        self.ledger.mark_mcap_complete(epoch);
    }

    pub fn route_batch(
        &mut self,
        batch: Arc<CapturedBatch>,
        membership: Option<RecordEpoch>,
        now: MonoTime,
    ) -> BatchRouting {
        if batch.events.len() > native_stream_types::MAX_NATIVE_BATCH_EVENTS {
            return BatchRouting::RejectedInvalidBatch;
        }
        if let Some(previous) = self.counters.first_sensor_clock_us
            && batch.sensor_clock_us < previous.max(self.counters.sensor_clock_us)
        {
            return BatchRouting::RejectedClockRegression {
                previous_us: self.counters.sensor_clock_us,
                current_us: batch.sensor_clock_us,
            };
        }
        let event_count = batch.events.len() as u64;
        let positive = batch.events.iter().filter(|event| event.on).count() as u64;
        let negative = event_count.saturating_sub(positive);
        self.counters.sensor_clock_us = batch.sensor_clock_us;
        self.counters.first_sensor_clock_us = Some(
            self.counters
                .first_sensor_clock_us
                .unwrap_or(batch.sensor_clock_us),
        );
        self.counters.total_events = self.counters.total_events.saturating_add(event_count);
        self.counters.positive_events = self.counters.positive_events.saturating_add(positive);
        self.counters.negative_events = self.counters.negative_events.saturating_add(negative);
        if let Some(health) = batch.health {
            self.counters.backlog = u32::try_from(health.backlog_packets).unwrap_or(u32::MAX);
            self.counters.dropped_packets = health.dropped_packets.unwrap_or(0);
            self.counters.dropped_packets_available = health.dropped_packets.is_some();
            self.counters.driver_status_available = true;
            self.counters.delivery_latency_ms_bits = health.delivery_latency_ms.to_bits();
        } else {
            self.counters.backlog = 0;
            self.counters.dropped_packets = 0;
            self.counters.dropped_packets_available = false;
            self.counters.driver_status_available = false;
            self.counters.delivery_latency_ms_bits = 0;
        }
        self.hot_pixel.observe(&batch.events, batch.sensor_clock_us);

        let preview_routed = !self.preview_settings.paused;
        if preview_routed {
            self.preview_routed_batches = self.preview_routed_batches.saturating_add(1);
        }

        let raw_membership = membership;
        let accepts = self.runtime.accepts_membership(membership);
        let mut queued_for_recording = false;
        if accepts {
            match self.queue.push_batch(Arc::clone(&batch)) {
                Ok(()) => {
                    queued_for_recording = true;
                    self.ledger.record_batch(
                        membership.or_else(|| self.runtime.active_raw_epoch()),
                        event_count,
                        batch.triggers.len() as u64,
                    );
                    if let Some(epoch) = membership.or_else(|| self.runtime.active_raw_epoch()) {
                        self.ledger.record_mcap(epoch, 0, 0, 0);
                    }
                }
                Err(error) => {
                    self.runtime.deactivate_request();
                    if let Some(unreported) = self.queue.take_unreported_failure() {
                        self.channels.latch_failure(
                            ChannelId::DerivedMcap,
                            FailureCategory::RecordingOverflow,
                            unreported,
                        );
                    } else {
                        self.channels.latch_failure(
                            ChannelId::DerivedMcap,
                            FailureCategory::RecordingOverflow,
                            error.to_string(),
                        );
                    }
                    self.note_derived_failure(DerivedOutputFailure::new(
                        crate::recording::mcap::DerivedOutputFailureKind::AdmissionOverflow,
                        "recording queue overflowed",
                    ));
                }
            }
        }
        self.rerun.submit_batch(Arc::clone(&batch));
        let mut diagnostics_requested = false;
        if batch
            .sensor_clock_us
            .saturating_sub(self.last_diagnostic_clock_us)
            >= DIAGNOSTIC_INTERVAL_US
        {
            self.last_diagnostic_clock_us = batch.sensor_clock_us;
            self.diagnostics_requested = self.diagnostics_requested.saturating_add(1);
            diagnostics_requested = true;
        }
        let _ = now;
        BatchRouting::Accepted {
            queued_for_recording,
            raw_membership,
            diagnostics_requested,
            preview_routed,
        }
    }

    pub fn route_piezo(
        &mut self,
        batch: Arc<PiezoBatch>,
        membership: Option<RecordEpoch>,
        now: MonoTime,
    ) -> PiezoDrainOutcome {
        let samples = batch.samples.len() as u64;
        let active_epoch = self.runtime.active_raw_epoch();
        let outcome = if let Some(epoch) = active_epoch {
            match self.queue.push_raw_piezo(epoch, Arc::clone(&batch)) {
                Ok(()) => {
                    self.ledger.record_piezo(Some(epoch), samples);
                    self.ledger.record_spool(epoch, samples);
                    PiezoDrainOutcome::RawQueued { epoch, samples }
                }
                Err(error) => {
                    let error = error.to_string();
                    self.queue.request_raw_fatal_failure(error.clone());
                    self.channels.latch_failure(
                        ChannelId::PiezoSpool,
                        FailureCategory::PiezoSpool,
                        error,
                    );
                    PiezoDrainOutcome::RawQueueOverflow { epoch }
                }
            }
        } else if self.runtime.is_requested() {
            match self.queue.push_piezo(Arc::clone(&batch)) {
                Ok(()) => PiezoDrainOutcome::DerivedQueued { samples },
                Err(_) => {
                    self.runtime.deactivate_request();
                    if let Some(unreported) = self.queue.take_unreported_failure() {
                        self.channels.latch_failure(
                            ChannelId::DerivedMcap,
                            FailureCategory::RecordingOverflow,
                            unreported,
                        );
                    }
                    PiezoDrainOutcome::DerivedQueueOverflow
                }
            }
        } else {
            PiezoDrainOutcome::Ignored
        };
        let _ = membership;
        let _ = now;
        self.rerun.submit_piezo(batch);
        outcome
    }

    pub fn recording_lifecycle(&self) -> RecordingLifecycle {
        self.stats.lifecycle()
    }

    pub fn raw_phase(&self) -> RawTrialPhase {
        self.stats.raw.phase()
    }

    pub fn shutdown(&mut self) {
        self.hot_pixel.evidence.invalidate_for_camera_reopen();
        self.rerun.shutdown();
        self.queue.close_for_shutdown(None);
        self.runtime.deactivate_request();
    }

    pub fn rerun_callback_noop() -> Duration {
        Duration::ZERO
    }

    pub fn health(&self, channel: ChannelId) -> &ChannelHealth {
        self.channels.health(channel)
    }

    pub fn any_channel_failed(&self, channel: ChannelId) -> bool {
        self.health(channel).state == ChannelHealthState::Failed
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AcquisitionCore, BatchRouting, PiezoDrainOutcome, RerunActor, RerunCommand, RerunLifecycle,
    };
    use crate::hot_pixel::HotPixelRuntime;
    use crate::ports::CapturedBatch;
    use crate::preview::PreviewSettings;
    use crate::recording::channel::ChannelId;
    use crate::recording::mcap::DerivedOutputFailure;
    use crate::recording::mcap::DerivedOutputFailureKind;
    use crate::time::MonoTime;
    use native_stream_types::{
        EVK4_HOT_PIXEL_PROFILE, NativeEvent, NativeTrigger, PiezoBatch, PiezoSample,
    };
    use std::sync::Arc;

    fn batch(sensor_clock_us: u64, events: usize) -> Arc<CapturedBatch> {
        Arc::new(CapturedBatch {
            events: (0..events)
                .map(|index| NativeEvent {
                    t_us: sensor_clock_us.saturating_sub(events as u64) + index as u64,
                    x: (index % 8) as u16,
                    y: 2,
                    on: index % 2 == 0,
                })
                .collect(),
            triggers: vec![NativeTrigger {
                t_us: sensor_clock_us,
                id: 3,
                rising: true,
            }],
            sensor_clock_us,
            received_monotonic_ns: sensor_clock_us * 1_000,
            health: None,
        })
    }

    #[test]
    fn route_batch_is_lossless_and_derived_failure_keeps_raw_active() {
        let runtime = HotPixelRuntime::new(capture_protocol_core::HotPixelProfileState::Active(
            EVK4_HOT_PIXEL_PROFILE,
        ))
        .unwrap();
        let mut core = AcquisitionCore::new(runtime, PreviewSettings::default());
        let epoch = core
            .begin_raw_recording("trial.mcap", "trial.evt3")
            .unwrap();
        core.queue
            .push_control(crate::queue::RecordingQueueEntry::Start {
                path: "trial.mcap".into(),
                configuration_bytes: 0,
                storage: crate::ports::RecordingStorageHandle::new(1),
            })
            .unwrap();
        let _ = core.queue.pop();
        core.queue.complete_start_operation(true);
        let routed = core.route_batch(batch(100, 4), Some(epoch), MonoTime::ZERO);
        assert!(matches!(
            routed,
            BatchRouting::Accepted {
                queued_for_recording: true,
                ..
            }
        ));
        assert_eq!(core.counters().total_events, 4);
        assert_eq!(
            core.stats().raw.phase(),
            crate::recording::raw::RawTrialPhase::Active
        );
        core.note_derived_failure(DerivedOutputFailure::new(
            DerivedOutputFailureKind::AdmissionOverflow,
            "derived overflow",
        ));
        assert!(core.any_channel_failed(ChannelId::DerivedMcap));
        assert!(!core.any_channel_failed(ChannelId::RawEvidence));
        assert_eq!(
            core.stats().raw.phase(),
            crate::recording::raw::RawTrialPhase::Active
        );
        let regression = core.route_batch(batch(50, 1), Some(epoch), MonoTime::ZERO);
        assert!(matches!(
            regression,
            BatchRouting::RejectedClockRegression { .. }
        ));
        let piezo = Arc::new(PiezoBatch {
            samples: vec![PiezoSample {
                device_us: 100,
                raw: 400,
                host_mono_ns: 1_000,
            }],
        });
        assert!(matches!(
            core.route_piezo(piezo, None, MonoTime::ZERO),
            PiezoDrainOutcome::RawQueued { samples: 1, .. }
        ));
        assert!(core.queue().raw_piezo_queued_bytes() > 0);
        core.complete_raw_recording(super::RawRecordingCompletion {
            epoch,
            complete: true,
            blocks_admitted: 1,
            blocks_written: 1,
            bytes_written: 32,
            failure: None,
            now: MonoTime::ZERO,
        });
        core.complete_derived_recording(epoch, 4, 1, 1, 128, None);
        assert_eq!(
            core.stats().raw.phase(),
            crate::recording::raw::RawTrialPhase::Complete
        );
        assert_eq!(
            core.stats().derived.phase,
            crate::recording::mcap::DerivedMcapPhase::Complete
        );
        let summary = core.ledger().verify_trial(epoch).unwrap();
        assert_eq!(summary.events_admitted, 4);
        assert_eq!(summary.triggers_admitted, 1);
    }

    #[test]
    fn rerun_replace_latest_never_blocks_acquisition_and_reports_skips() {
        let mut rerun = RerunActor::new();
        rerun.handle_command(RerunCommand::Enable);
        assert_eq!(rerun.lifecycle(), RerunLifecycle::Connecting);
        rerun.connected();
        rerun.submit_batch(batch(10, 2));
        rerun.submit_batch(batch(20, 2));
        assert_eq!(rerun.sampled_events(), 4);
        assert_eq!(rerun.skipped_batches(), 1);
        assert!(rerun.queue_bytes() > 0);
        rerun.fail("viewer crashed");
        assert_eq!(rerun.lifecycle(), RerunLifecycle::Failed);
        assert_eq!(rerun.queue_bytes(), 0);
        assert!(rerun.take_batch().is_none());
    }
}
