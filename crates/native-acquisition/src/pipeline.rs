use std::sync::Arc;
use std::time::Duration;

use capture_protocol_core::wire;
use native_stream_types::{NativeBatch, NativeDriverHealth, NativeEvent, PiezoBatch};

use crate::category::FailureCategory;
use crate::hot_pixel::HotPixelRuntime;
use crate::piezo::PiezoPhase;
use crate::ports::{CapturedBatch, RecordingStorageError};
use crate::preview::{PreviewSettings, ReplaceLatestSlot};
use crate::queue::{QueueError, RecordingQueueCore};
use crate::recording::channel::{ChannelHealth, ChannelHealthState, ChannelId, ChannelRegistry};
use crate::recording::ledger::LosslessLedger;
use crate::recording::mcap::{
    DerivedMcapPhase, DerivedMcapStats, DerivedOutputFailure, DerivedOutputFailureKind,
};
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

pub trait RoutingBatch {
    fn events(&self) -> &[NativeEvent];
    fn trigger_count(&self) -> usize;
    fn sensor_clock_us(&self) -> u64;
    fn health(&self) -> Option<NativeDriverHealth>;
}

impl RoutingBatch for CapturedBatch {
    fn events(&self) -> &[NativeEvent] {
        &self.events
    }

    fn trigger_count(&self) -> usize {
        self.triggers.len()
    }

    fn sensor_clock_us(&self) -> u64 {
        self.sensor_clock_us
    }

    fn health(&self) -> Option<NativeDriverHealth> {
        self.health
    }
}

impl RoutingBatch for NativeBatch {
    fn events(&self) -> &[NativeEvent] {
        &self.events
    }

    fn trigger_count(&self) -> usize {
        self.triggers.len()
    }

    fn sensor_clock_us(&self) -> u64 {
        self.sensor_clock_us
    }

    fn health(&self) -> Option<NativeDriverHealth> {
        self.health
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatchRejection {
    InvalidBatch { event_count: usize, limit: usize },
    ClockRegression { previous_us: u64, current_us: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcceptedBatch {
    pub event_count: u64,
    pub positive_events: u64,
    pub negative_events: u64,
    pub preview_routed: bool,
    pub diagnostics_requested: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BatchRoutingState {
    counters: AcquisitionCounters,
    last_diagnostic_clock_us: u64,
    diagnostics_requested: u64,
    preview_routed_batches: u64,
}

impl BatchRoutingState {
    pub fn new(counters: AcquisitionCounters, last_diagnostic_clock_us: u64) -> Self {
        Self {
            counters,
            last_diagnostic_clock_us,
            diagnostics_requested: 0,
            preview_routed_batches: 0,
        }
    }

    pub fn counters(&self) -> AcquisitionCounters {
        self.counters
    }

    pub fn last_diagnostic_clock_us(&self) -> u64 {
        self.last_diagnostic_clock_us
    }

    pub fn diagnostics_requested(&self) -> u64 {
        self.diagnostics_requested
    }

    pub fn preview_routed_batches(&self) -> u64 {
        self.preview_routed_batches
    }

    pub fn route<B: RoutingBatch + ?Sized>(
        &mut self,
        batch: &B,
        preview_paused: bool,
    ) -> Result<AcceptedBatch, BatchRejection> {
        let events = batch.events();
        if events.len() > native_stream_types::MAX_NATIVE_BATCH_EVENTS {
            return Err(BatchRejection::InvalidBatch {
                event_count: events.len(),
                limit: native_stream_types::MAX_NATIVE_BATCH_EVENTS,
            });
        }
        let sensor_clock_us = batch.sensor_clock_us();
        if let Some(previous) = self.counters.first_sensor_clock_us
            && sensor_clock_us < previous.max(self.counters.sensor_clock_us)
        {
            return Err(BatchRejection::ClockRegression {
                previous_us: self.counters.sensor_clock_us,
                current_us: sensor_clock_us,
            });
        }
        let event_count = events.len() as u64;
        let positive_events = events.iter().filter(|event| event.on).count() as u64;
        let negative_events = event_count.saturating_sub(positive_events);
        self.counters.sensor_clock_us = sensor_clock_us;
        self.counters.first_sensor_clock_us = Some(
            self.counters
                .first_sensor_clock_us
                .unwrap_or(sensor_clock_us),
        );
        self.counters.total_events = self.counters.total_events.saturating_add(event_count);
        self.counters.positive_events = self
            .counters
            .positive_events
            .saturating_add(positive_events);
        self.counters.negative_events = self
            .counters
            .negative_events
            .saturating_add(negative_events);
        if let Some(health) = batch.health() {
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
        let preview_routed = !preview_paused;
        if preview_routed {
            self.preview_routed_batches = self.preview_routed_batches.saturating_add(1);
        }
        let diagnostics_requested =
            sensor_clock_us.saturating_sub(self.last_diagnostic_clock_us) >= DIAGNOSTIC_INTERVAL_US;
        if diagnostics_requested {
            self.last_diagnostic_clock_us = sensor_clock_us;
            self.diagnostics_requested = self.diagnostics_requested.saturating_add(1);
        }
        Ok(AcceptedBatch {
            event_count,
            positive_events,
            negative_events,
            preview_routed,
            diagnostics_requested,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingMembership {
    Live,
    Unrecorded,
    RawEpoch(RecordEpoch),
}

impl RecordingMembership {
    pub const fn from_record_epoch(epoch: Option<RecordEpoch>) -> Self {
        match epoch {
            Some(epoch) => Self::RawEpoch(epoch),
            None => Self::Live,
        }
    }

    pub const fn epoch(self) -> Option<RecordEpoch> {
        match self {
            Self::Live | Self::Unrecorded => None,
            Self::RawEpoch(epoch) => Some(epoch),
        }
    }

    pub fn accepted_by(self, runtime: &RecordingRuntimeCore) -> bool {
        match self {
            Self::Live => runtime.accepts_membership(None),
            Self::Unrecorded => false,
            Self::RawEpoch(epoch) => runtime.accepts_membership(Some(epoch)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RerunSubmission {
    Submit,
    Skip,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelFailureTransition {
    pub channel: ChannelId,
    pub category: FailureCategory,
    pub message: String,
    pub publish: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordingBatchRoute {
    Skipped,
    Queued {
        epoch: Option<RecordEpoch>,
        events: u64,
        triggers: u64,
    },
    Overflow {
        channel_failure: ChannelFailureTransition,
        derived_failure: DerivedOutputFailure,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingBatchOutcome {
    pub route: RecordingBatchRoute,
    pub rerun: RerunSubmission,
}

impl RecordingBatchOutcome {
    pub fn channel_failure(&self) -> Option<&ChannelFailureTransition> {
        match &self.route {
            RecordingBatchRoute::Overflow {
                channel_failure, ..
            } => Some(channel_failure),
            RecordingBatchRoute::Skipped | RecordingBatchRoute::Queued { .. } => None,
        }
    }

    pub fn failure_publication(&self) -> Option<&ChannelFailureTransition> {
        self.channel_failure().filter(|failure| failure.publish)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RecordingAdmissionError {
    #[error("recording batch admission failed: {source}")]
    Queue {
        #[source]
        source: QueueError,
    },
}

impl RecordingAdmissionError {
    pub fn queue(source: QueueError) -> Self {
        Self::Queue { source }
    }

    pub fn queue_error(&self) -> &QueueError {
        match self {
            Self::Queue { source } => source,
        }
    }
}

impl From<QueueError> for RecordingAdmissionError {
    fn from(source: QueueError) -> Self {
        Self::queue(source)
    }
}

pub trait RecordingBatchSink<B: RoutingBatch + ?Sized> {
    fn admit_recording_batch(&mut self, batch: &Arc<B>) -> Result<(), RecordingAdmissionError>;
    fn take_unreported_admission_failure(&mut self) -> Option<QueueError>;
}

impl RecordingBatchSink<CapturedBatch> for RecordingQueueCore {
    fn admit_recording_batch(
        &mut self,
        batch: &Arc<CapturedBatch>,
    ) -> Result<(), RecordingAdmissionError> {
        self.push_batch(Arc::clone(batch))
            .map_err(RecordingAdmissionError::from)
    }

    fn take_unreported_admission_failure(&mut self) -> Option<QueueError> {
        self.take_unreported_failure()
    }
}

pub fn route_recording_batch<B, Q>(
    runtime: &mut RecordingRuntimeCore,
    membership: RecordingMembership,
    batch: &Arc<B>,
    queue: &mut Q,
) -> RecordingBatchOutcome
where
    B: RoutingBatch + ?Sized,
    Q: RecordingBatchSink<B>,
{
    if !membership.accepted_by(runtime) {
        return RecordingBatchOutcome {
            route: RecordingBatchRoute::Skipped,
            rerun: RerunSubmission::Submit,
        };
    }
    let epoch = membership.epoch().or_else(|| runtime.active_raw_epoch());
    let events = batch.events().len() as u64;
    let triggers = batch.trigger_count() as u64;
    let route = match queue.admit_recording_batch(batch) {
        Ok(()) => RecordingBatchRoute::Queued {
            epoch,
            events,
            triggers,
        },
        Err(error) => {
            runtime.deactivate_request();
            let (cause, publish) = match queue.take_unreported_admission_failure() {
                Some(reported) => (reported, true),
                None => (error.queue_error().clone(), false),
            };
            RecordingBatchRoute::Overflow {
                channel_failure: ChannelFailureTransition {
                    channel: ChannelId::DerivedMcap,
                    category: FailureCategory::RecordingOverflow,
                    message: cause.to_string(),
                    publish,
                },
                derived_failure: DerivedOutputFailure::new(
                    DerivedOutputFailureKind::AdmissionOverflow,
                    "recording queue overflowed",
                ),
            }
        }
    };
    RecordingBatchOutcome {
        route,
        rerun: RerunSubmission::Submit,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PiezoBatchRoute {
    Ignored,
    RawQueued {
        epoch: RecordEpoch,
        samples: u64,
    },
    DerivedQueued {
        samples: u64,
    },
    RawQueueOverflow {
        epoch: RecordEpoch,
        channel_failure: ChannelFailureTransition,
    },
    DerivedQueueOverflow {
        channel_failure: ChannelFailureTransition,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiezoBatchOutcome {
    pub route: PiezoBatchRoute,
    pub rerun: RerunSubmission,
}

impl PiezoBatchOutcome {
    pub fn channel_failure(&self) -> Option<&ChannelFailureTransition> {
        match &self.route {
            PiezoBatchRoute::RawQueueOverflow {
                channel_failure, ..
            } => Some(channel_failure),
            PiezoBatchRoute::DerivedQueueOverflow { channel_failure } => Some(channel_failure),
            PiezoBatchRoute::Ignored
            | PiezoBatchRoute::RawQueued { .. }
            | PiezoBatchRoute::DerivedQueued { .. } => None,
        }
    }

    pub fn failure_publication(&self) -> Option<&ChannelFailureTransition> {
        self.channel_failure().filter(|failure| failure.publish)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PiezoAdmissionError {
    #[error("piezo batch admission failed: {source}")]
    Queue {
        #[source]
        source: QueueError,
    },
}

impl PiezoAdmissionError {
    pub fn queue(source: QueueError) -> Self {
        Self::Queue { source }
    }

    pub fn queue_error(&self) -> &QueueError {
        match self {
            Self::Queue { source } => source,
        }
    }
}

impl From<QueueError> for PiezoAdmissionError {
    fn from(source: QueueError) -> Self {
        Self::queue(source)
    }
}

pub trait PiezoBatchSink {
    fn admit_raw_piezo(
        &mut self,
        epoch: RecordEpoch,
        batch: &Arc<PiezoBatch>,
    ) -> Result<(), PiezoAdmissionError>;
    fn admit_derived_piezo(&mut self, batch: &Arc<PiezoBatch>) -> Result<(), PiezoAdmissionError>;
    fn report_raw_piezo_fatal(&mut self, error: &PiezoAdmissionError);
    fn take_unreported_admission_failure(&mut self) -> Option<QueueError>;
}

impl PiezoBatchSink for RecordingQueueCore {
    fn admit_raw_piezo(
        &mut self,
        epoch: RecordEpoch,
        batch: &Arc<PiezoBatch>,
    ) -> Result<(), PiezoAdmissionError> {
        self.push_raw_piezo(epoch, Arc::clone(batch))
            .map_err(PiezoAdmissionError::from)
    }

    fn admit_derived_piezo(&mut self, batch: &Arc<PiezoBatch>) -> Result<(), PiezoAdmissionError> {
        self.push_piezo(Arc::clone(batch))
            .map_err(PiezoAdmissionError::from)
    }

    fn report_raw_piezo_fatal(&mut self, error: &PiezoAdmissionError) {
        self.request_raw_fatal_failure(error.to_string());
    }

    fn take_unreported_admission_failure(&mut self) -> Option<QueueError> {
        self.take_unreported_failure()
    }
}

pub fn route_piezo_batch<Q>(
    runtime: &mut RecordingRuntimeCore,
    batch: &Arc<PiezoBatch>,
    queue: &mut Q,
) -> PiezoBatchOutcome
where
    Q: PiezoBatchSink,
{
    let samples = batch.samples.len() as u64;
    let route = if let Some(epoch) = runtime.active_raw_epoch() {
        match queue.admit_raw_piezo(epoch, batch) {
            Ok(()) => PiezoBatchRoute::RawQueued { epoch, samples },
            Err(error) => {
                queue.report_raw_piezo_fatal(&error);
                PiezoBatchRoute::RawQueueOverflow {
                    epoch,
                    channel_failure: ChannelFailureTransition {
                        channel: ChannelId::PiezoSpool,
                        category: FailureCategory::PiezoSpool,
                        message: error.queue_error().to_string(),
                        publish: true,
                    },
                }
            }
        }
    } else if runtime.is_requested() {
        match queue.admit_derived_piezo(batch) {
            Ok(()) => PiezoBatchRoute::DerivedQueued { samples },
            Err(error) => {
                runtime.deactivate_request();
                let (cause, publish) = match queue.take_unreported_admission_failure() {
                    Some(reported) => (reported, true),
                    None => (error.queue_error().clone(), false),
                };
                PiezoBatchRoute::DerivedQueueOverflow {
                    channel_failure: ChannelFailureTransition {
                        channel: ChannelId::DerivedMcap,
                        category: FailureCategory::RecordingOverflow,
                        message: cause.to_string(),
                        publish,
                    },
                }
            }
        }
    } else {
        PiezoBatchRoute::Ignored
    };
    PiezoBatchOutcome {
        route,
        rerun: RerunSubmission::Submit,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PiezoStatus {
    pub phase: wire::PiezoPhase,
    pub port: Option<String>,
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PiezoStatusUpdate {
    pub status: PiezoStatus,
    pub changed: bool,
}

impl PiezoStatus {
    pub fn from_phase(phase: &PiezoPhase) -> Self {
        match phase {
            PiezoPhase::Absent => Self {
                phase: wire::PiezoPhase::Absent,
                port: None,
                message: None,
            },
            PiezoPhase::Connecting { port } => Self {
                phase: wire::PiezoPhase::Connecting,
                port: Some(port.clone()),
                message: None,
            },
            PiezoPhase::Streaming { port } => Self {
                phase: wire::PiezoPhase::Streaming,
                port: Some(port.clone()),
                message: None,
            },
            PiezoPhase::Failed { port, message } => Self {
                phase: wire::PiezoPhase::Failed,
                port: Some(port.clone()),
                message: Some(message.clone()),
            },
        }
    }

    pub fn transition(
        previous_phase: wire::PiezoPhase,
        previous_port: Option<&str>,
        previous_message: Option<&str>,
        phase: &PiezoPhase,
    ) -> PiezoStatusUpdate {
        let status = Self::from_phase(phase);
        let changed = status.phase != previous_phase
            || status.port.as_deref() != previous_port
            || status.message.as_deref() != previous_message;
        PiezoStatusUpdate { status, changed }
    }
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
    routing: BatchRoutingState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RawRecordingCompletionOutcome<'a> {
    Complete,
    Failed { reason: &'a str },
    Incomplete,
}

impl RawRecordingCompletionOutcome<'_> {
    pub fn is_complete(&self) -> bool {
        matches!(self, Self::Complete)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawRecordingCompletion<'a> {
    pub epoch: RecordEpoch,
    pub blocks_admitted: u64,
    pub blocks_written: u64,
    pub bytes_written: u64,
    pub outcome: RawRecordingCompletionOutcome<'a>,
    pub now: MonoTime,
}

impl<'a> RawRecordingCompletion<'a> {
    pub fn complete(
        epoch: RecordEpoch,
        blocks_admitted: u64,
        blocks_written: u64,
        bytes_written: u64,
        now: MonoTime,
    ) -> Self {
        Self {
            epoch,
            blocks_admitted,
            blocks_written,
            bytes_written,
            outcome: RawRecordingCompletionOutcome::Complete,
            now,
        }
    }

    pub fn failed(
        epoch: RecordEpoch,
        blocks_admitted: u64,
        blocks_written: u64,
        bytes_written: u64,
        reason: &'a str,
        now: MonoTime,
    ) -> Self {
        Self {
            epoch,
            blocks_admitted,
            blocks_written,
            bytes_written,
            outcome: RawRecordingCompletionOutcome::Failed { reason },
            now,
        }
    }

    pub fn incomplete(
        epoch: RecordEpoch,
        blocks_admitted: u64,
        blocks_written: u64,
        bytes_written: u64,
        now: MonoTime,
    ) -> Self {
        Self {
            epoch,
            blocks_admitted,
            blocks_written,
            bytes_written,
            outcome: RawRecordingCompletionOutcome::Incomplete,
            now,
        }
    }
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
            routing: BatchRoutingState::new(AcquisitionCounters::default(), 0),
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
        self.routing.counters()
    }

    pub fn diagnostics_requested(&self) -> u64 {
        self.routing.diagnostics_requested()
    }

    pub fn preview_routed_batches(&self) -> u64 {
        self.routing.preview_routed_batches()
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

    pub fn note_storage_cleanup_failure(
        &mut self,
        channel: ChannelId,
        category: FailureCategory,
        error: &RecordingStorageError,
    ) -> ChannelFailureTransition {
        let message = error.to_string();
        let publish = !self.channels.is_failed(channel);
        if publish {
            self.channels
                .latch_failure(channel, category, message.clone());
            if self.stats.failure.is_none() {
                self.stats.failure = Some(message.clone());
            }
            if channel == ChannelId::DerivedMcap
                && self.stats.derived.failure.is_none()
                && !self.stats.derived.is_complete()
            {
                self.stats
                    .derived
                    .live_unavailable(DerivedOutputFailure::recovery(message.clone()));
            }
        }
        ChannelFailureTransition {
            channel,
            category,
            message,
            publish,
        }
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

    fn fail_raw_recording(&mut self, failure: RawFinalizeFailure) {
        let message = failure.message().to_owned();
        self.stats.raw.fail_finalization(failure);
        self.channels.latch_failure(
            ChannelId::RawEvidence,
            FailureCategory::RecordingRawFinalize,
            message,
        );
    }

    pub fn complete_raw_recording(&mut self, completion: RawRecordingCompletion<'_>) {
        let RawRecordingCompletion {
            epoch,
            blocks_admitted,
            blocks_written,
            bytes_written,
            outcome,
            now: _now,
        } = completion;
        if self.runtime.active_raw_epoch() == Some(epoch) {
            self.runtime.raw_mut().detach();
            self.runtime.raw_mut().begin_finalization();
        }
        self.runtime.deactivate_request();
        match outcome {
            RawRecordingCompletionOutcome::Complete => {
                match self.stats.raw.path().map(str::to_owned) {
                    Some(path) => {
                        self.stats.raw = RawTrialState::Complete {
                            path,
                            bytes_written,
                            blocks_admitted,
                            blocks_written,
                        };
                        self.ledger.mark_raw_complete(epoch);
                    }
                    None => self.fail_raw_recording(RawFinalizeFailure::new(
                        RawFinalizeFailureKind::MissingEvidencePath,
                        wire::RecordingOutcome::FailedIncomplete,
                        "raw EVT3 evidence path is missing",
                    )),
                }
            }
            RawRecordingCompletionOutcome::Failed { reason } => {
                self.fail_raw_recording(RawFinalizeFailure::new(
                    RawFinalizeFailureKind::IncompleteEvidence,
                    wire::RecordingOutcome::FailedIncomplete,
                    reason,
                ));
            }
            RawRecordingCompletionOutcome::Incomplete => {
                self.fail_raw_recording(RawFinalizeFailure::new(
                    RawFinalizeFailureKind::IncompleteEvidence,
                    wire::RecordingOutcome::FailedIncomplete,
                    "raw EVT3 evidence is incomplete",
                ));
            }
        }
        self.runtime.raw_mut().complete_finalization();
        self.ledger.end_trial();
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
        self.ledger.record_mcap(
            epoch,
            events_written,
            triggers_written,
            piezo_samples_written,
        );
        self.ledger.mark_mcap_complete(epoch);
    }

    pub fn route_batch(
        &mut self,
        batch: Arc<CapturedBatch>,
        membership: Option<RecordEpoch>,
        _now: MonoTime,
    ) -> BatchRouting {
        let accepted = match self
            .routing
            .route(batch.as_ref(), self.preview_settings.paused)
        {
            Ok(accepted) => accepted,
            Err(BatchRejection::InvalidBatch { .. }) => {
                return BatchRouting::RejectedInvalidBatch;
            }
            Err(BatchRejection::ClockRegression {
                previous_us,
                current_us,
            }) => {
                return BatchRouting::RejectedClockRegression {
                    previous_us,
                    current_us,
                };
            }
        };
        self.hot_pixel.observe(&batch.events, batch.sensor_clock_us);
        let RecordingBatchOutcome { route, rerun } = route_recording_batch(
            &mut self.runtime,
            RecordingMembership::from_record_epoch(membership),
            &batch,
            &mut self.queue,
        );
        let mut queued_for_recording = false;
        match route {
            RecordingBatchRoute::Skipped => {}
            RecordingBatchRoute::Queued {
                epoch,
                events,
                triggers,
            } => {
                queued_for_recording = true;
                self.ledger.record_batch(epoch, events, triggers);
            }
            RecordingBatchRoute::Overflow {
                channel_failure,
                derived_failure,
            } => {
                self.channels.latch_failure(
                    channel_failure.channel,
                    channel_failure.category,
                    channel_failure.message,
                );
                self.note_derived_failure(derived_failure);
            }
        }
        match rerun {
            RerunSubmission::Submit => self.rerun.submit_batch(Arc::clone(&batch)),
            RerunSubmission::Skip => {}
        }
        BatchRouting::Accepted {
            queued_for_recording,
            raw_membership: membership,
            diagnostics_requested: accepted.diagnostics_requested,
            preview_routed: accepted.preview_routed,
        }
    }

    pub fn route_piezo(
        &mut self,
        batch: Arc<PiezoBatch>,
        _membership: Option<RecordEpoch>,
        _now: MonoTime,
    ) -> PiezoDrainOutcome {
        let PiezoBatchOutcome { route, rerun } =
            route_piezo_batch(&mut self.runtime, &batch, &mut self.queue);
        let outcome = match route {
            PiezoBatchRoute::Ignored => PiezoDrainOutcome::Ignored,
            PiezoBatchRoute::RawQueued { epoch, samples } => {
                self.ledger.record_piezo(Some(epoch), samples);
                self.ledger.record_spool(epoch, samples);
                PiezoDrainOutcome::RawQueued { epoch, samples }
            }
            PiezoBatchRoute::DerivedQueued { samples } => {
                PiezoDrainOutcome::DerivedQueued { samples }
            }
            PiezoBatchRoute::RawQueueOverflow {
                epoch,
                channel_failure,
            } => {
                self.channels.latch_failure(
                    channel_failure.channel,
                    channel_failure.category,
                    channel_failure.message,
                );
                PiezoDrainOutcome::RawQueueOverflow { epoch }
            }
            PiezoBatchRoute::DerivedQueueOverflow { channel_failure } => {
                self.channels.latch_failure(
                    channel_failure.channel,
                    channel_failure.category,
                    channel_failure.message,
                );
                PiezoDrainOutcome::DerivedQueueOverflow
            }
        };
        match rerun {
            RerunSubmission::Submit => self.rerun.submit_piezo(batch),
            RerunSubmission::Skip => {}
        }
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
        AcquisitionCore, BatchRouting, PiezoAdmissionError, PiezoBatchRoute, PiezoBatchSink,
        PiezoDrainOutcome, RawRecordingCompletion, RawRecordingCompletionOutcome,
        RecordingAdmissionError, RecordingBatchRoute, RecordingBatchSink, RecordingMembership,
        RerunActor, RerunCommand, RerunLifecycle, route_piezo_batch, route_recording_batch,
    };
    use crate::FailureCategory;
    use crate::hot_pixel::HotPixelRuntime;
    use crate::ports::{
        CapturedBatch, RecordingStorageError, RecordingStorageFailure, RecordingStorageHandle,
        RecordingStorageOperation, RecordingStorageSourceError,
    };
    use crate::preview::PreviewSettings;
    use crate::queue::QueueError;
    use crate::recording::RecordEpoch;
    use crate::recording::RecordingRuntimeCore;
    use crate::recording::channel::ChannelId;
    use crate::recording::mcap::DerivedOutputFailure;
    use crate::recording::mcap::DerivedOutputFailureKind;
    use crate::recording::raw::{RawFinalizeFailureKind, RawTrialPhase};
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
        assert!(core.queue.pop().is_some());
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
        core.complete_raw_recording(RawRecordingCompletion::complete(
            epoch,
            1,
            1,
            32,
            MonoTime::ZERO,
        ));
        assert!(core.stats().raw.failure().is_none());
        core.complete_derived_recording(epoch, 4, 1, 1, 128, None);
        assert_eq!(
            core.stats().raw.phase(),
            crate::recording::raw::RawTrialPhase::Complete
        );
        assert_eq!(core.stats().raw.path(), Some("trial.evt3"));
        assert_eq!(
            core.stats().derived.phase,
            crate::recording::mcap::DerivedMcapPhase::Complete
        );
        let summary = core.ledger().verify_trial(epoch).unwrap();
        assert_eq!(summary.events_admitted, 4);
        assert_eq!(summary.triggers_admitted, 1);
    }

    struct RecordingFailureSink {
        admission: Option<RecordingAdmissionError>,
        unreported: Option<QueueError>,
    }

    impl RecordingBatchSink<CapturedBatch> for RecordingFailureSink {
        fn admit_recording_batch(
            &mut self,
            _batch: &Arc<CapturedBatch>,
        ) -> Result<(), RecordingAdmissionError> {
            match self.admission.take() {
                Some(error) => Err(error),
                None => Ok(()),
            }
        }

        fn take_unreported_admission_failure(&mut self) -> Option<QueueError> {
            self.unreported.take()
        }
    }

    struct PiezoFailureSink {
        raw_admission: Option<PiezoAdmissionError>,
        derived_admission: Option<PiezoAdmissionError>,
        unreported: Option<QueueError>,
        raw_fatal: Vec<PiezoAdmissionError>,
    }

    impl PiezoBatchSink for PiezoFailureSink {
        fn admit_raw_piezo(
            &mut self,
            _epoch: crate::recording::RecordEpoch,
            _batch: &Arc<PiezoBatch>,
        ) -> Result<(), PiezoAdmissionError> {
            match self.raw_admission.take() {
                Some(error) => Err(error),
                None => Ok(()),
            }
        }

        fn admit_derived_piezo(
            &mut self,
            _batch: &Arc<PiezoBatch>,
        ) -> Result<(), PiezoAdmissionError> {
            match self.derived_admission.take() {
                Some(error) => Err(error),
                None => Ok(()),
            }
        }

        fn report_raw_piezo_fatal(&mut self, error: &PiezoAdmissionError) {
            self.raw_fatal.push(error.clone());
        }

        fn take_unreported_admission_failure(&mut self) -> Option<QueueError> {
            self.unreported.take()
        }
    }

    #[test]
    fn recording_admission_failures_preserve_source_and_dedupe_publication() {
        fn assert_send_sync_static<T: Send + Sync + 'static>() {}
        assert_send_sync_static::<RecordingAdmissionError>();
        assert_send_sync_static::<PiezoAdmissionError>();
        let mut runtime = RecordingRuntimeCore::new();
        runtime.activate_request();
        let batch = batch(100, 4);
        let queue_error = QueueError::PendingBytesExceeded { limit: 64 };
        let admission = RecordingAdmissionError::queue(queue_error.clone());
        let source = std::error::Error::source(&admission)
            .and_then(|source| source.downcast_ref::<QueueError>());
        assert_eq!(source, Some(&queue_error));
        let mut sink = RecordingFailureSink {
            admission: Some(admission),
            unreported: Some(queue_error.clone()),
        };
        let outcome =
            route_recording_batch(&mut runtime, RecordingMembership::Live, &batch, &mut sink);
        assert!(!runtime.is_requested());
        let failure = outcome
            .failure_publication()
            .expect("first admission failure publishes");
        assert_eq!(failure.channel, ChannelId::DerivedMcap);
        assert_eq!(failure.message, queue_error.to_string());
        assert!(failure.publish);
        assert!(matches!(
            outcome.route,
            RecordingBatchRoute::Overflow { .. }
        ));

        runtime.activate_request();
        let mut repeated = RecordingFailureSink {
            admission: Some(RecordingAdmissionError::queue(queue_error.clone())),
            unreported: None,
        };
        let outcome = route_recording_batch(
            &mut runtime,
            RecordingMembership::Live,
            &batch,
            &mut repeated,
        );
        let transition = outcome
            .channel_failure()
            .expect("deduplicated failure still latches the channel");
        assert!(!transition.publish);
        assert_eq!(transition.message, queue_error.to_string());
        assert!(outcome.failure_publication().is_none());
        assert!(!runtime.is_requested());
    }

    #[test]
    fn piezo_admission_failures_always_publish_typed_transitions() {
        let sample = Arc::new(PiezoBatch {
            samples: vec![PiezoSample {
                device_us: 100,
                raw: 400,
                host_mono_ns: 1_000,
            }],
        });
        let queue_error = QueueError::PendingBytesExceeded { limit: 32 };
        let admission = PiezoAdmissionError::queue(queue_error.clone());
        let source = std::error::Error::source(&admission)
            .and_then(|source| source.downcast_ref::<QueueError>());
        assert_eq!(source, Some(&queue_error));

        let mut runtime = RecordingRuntimeCore::new();
        runtime.activate_request();
        let mut sink = PiezoFailureSink {
            raw_admission: None,
            derived_admission: Some(admission.clone()),
            unreported: Some(queue_error.clone()),
            raw_fatal: Vec::new(),
        };
        let outcome = route_piezo_batch(&mut runtime, &sample, &mut sink);
        let failure = outcome
            .failure_publication()
            .expect("derived piezo overflow publishes");
        assert_eq!(failure.channel, ChannelId::DerivedMcap);
        assert_eq!(failure.message, queue_error.to_string());
        assert!(matches!(
            outcome.route,
            PiezoBatchRoute::DerivedQueueOverflow { .. }
        ));
        assert!(!runtime.is_requested());

        runtime.activate_request();
        let mut repeated = PiezoFailureSink {
            raw_admission: None,
            derived_admission: Some(admission),
            unreported: None,
            raw_fatal: Vec::new(),
        };
        let outcome = route_piezo_batch(&mut runtime, &sample, &mut repeated);
        let transition = outcome
            .channel_failure()
            .expect("derived piezo failure is never dropped");
        assert!(!transition.publish);
        assert_eq!(transition.message, queue_error.to_string());
        assert!(matches!(
            outcome.route,
            PiezoBatchRoute::DerivedQueueOverflow { .. }
        ));

        let epoch = runtime.raw_mut().begin();
        let mut raw = PiezoFailureSink {
            raw_admission: Some(PiezoAdmissionError::queue(
                QueueError::RawPiezoBytesExceeded { limit: 32 },
            )),
            derived_admission: None,
            unreported: None,
            raw_fatal: Vec::new(),
        };
        let outcome = route_piezo_batch(&mut runtime, &sample, &mut raw);
        let failure = outcome
            .failure_publication()
            .expect("raw piezo overflow publishes");
        assert_eq!(failure.channel, ChannelId::PiezoSpool);
        assert_eq!(
            failure.message,
            "raw piezo spool pending data exceeded its 32-byte budget"
        );
        assert_eq!(raw.raw_fatal.len(), 1);
        assert_eq!(
            raw.raw_fatal[0].queue_error(),
            &QueueError::RawPiezoBytesExceeded { limit: 32 }
        );
        assert!(matches!(
            outcome.route,
            PiezoBatchRoute::RawQueueOverflow { epoch: queued_epoch, .. } if queued_epoch == epoch
        ));
    }

    #[test]
    fn raw_recording_completion_preserves_typed_path_and_failure_outcomes() {
        let runtime = HotPixelRuntime::new(capture_protocol_core::HotPixelProfileState::Active(
            EVK4_HOT_PIXEL_PROFILE,
        ))
        .expect("hot pixel runtime");
        let mut core = AcquisitionCore::new(runtime, PreviewSettings::default());
        let epoch = RecordEpoch::from_sequence(1);
        core.complete_raw_recording(RawRecordingCompletion::complete(
            epoch,
            1,
            1,
            32,
            MonoTime::ZERO,
        ));
        assert!(core.any_channel_failed(ChannelId::RawEvidence));
        assert_eq!(
            core.health(ChannelId::RawEvidence)
                .failure
                .as_ref()
                .map(|failure| failure.message.as_str()),
            Some("raw EVT3 evidence path is missing")
        );
        assert_ne!(
            core.raw_phase(),
            crate::recording::raw::RawTrialPhase::Complete
        );

        let runtime = HotPixelRuntime::new(capture_protocol_core::HotPixelProfileState::Active(
            EVK4_HOT_PIXEL_PROFILE,
        ))
        .expect("hot pixel runtime");
        let mut core = AcquisitionCore::new(runtime, PreviewSettings::default());
        let epoch = core
            .begin_raw_recording("trial.mcap", "trial.evt3")
            .expect("recording start");
        core.complete_raw_recording(RawRecordingCompletion::failed(
            epoch,
            1,
            0,
            0,
            "raw storage sync failed",
            MonoTime::ZERO,
        ));
        let raw_failure = core.stats().raw.failure().expect("raw failure recorded");
        assert_eq!(raw_failure.kind, RawFinalizeFailureKind::IncompleteEvidence);
        assert_eq!(raw_failure.message(), "raw storage sync failed");
        assert_eq!(
            core.health(ChannelId::RawEvidence)
                .failure
                .as_ref()
                .map(|failure| failure.message.as_str()),
            Some("raw storage sync failed")
        );

        let runtime = HotPixelRuntime::new(capture_protocol_core::HotPixelProfileState::Active(
            EVK4_HOT_PIXEL_PROFILE,
        ))
        .expect("hot pixel runtime");
        let mut core = AcquisitionCore::new(runtime, PreviewSettings::default());
        let epoch = core
            .begin_raw_recording("trial.mcap", "trial.evt3")
            .expect("recording start");
        let completion = RawRecordingCompletion::incomplete(epoch, 1, 1, 16, MonoTime::ZERO);
        assert!(!completion.outcome.is_complete());
        assert!(RawRecordingCompletionOutcome::Complete.is_complete());
        core.complete_raw_recording(completion);
        let raw_failure = core.stats().raw.failure().expect("raw failure recorded");
        assert_eq!(raw_failure.kind, RawFinalizeFailureKind::IncompleteEvidence);
        assert_eq!(raw_failure.message(), "raw EVT3 evidence is incomplete");
    }

    #[test]
    fn storage_cleanup_failures_latch_independently_without_erasing_primary_or_raw() {
        let runtime = HotPixelRuntime::new(capture_protocol_core::HotPixelProfileState::Active(
            EVK4_HOT_PIXEL_PROFILE,
        ))
        .expect("hot pixel runtime");
        let mut core = AcquisitionCore::new(runtime, PreviewSettings::default());
        let epoch = core
            .begin_raw_recording("trial.mcap", "trial.evt3")
            .expect("recording start");
        core.note_derived_failure(DerivedOutputFailure::finish(
            "primary mcap finish failed",
        ));
        assert!(core.runtime().is_requested());
        assert!(core.runtime().raw_is_active());

        let derived_cleanup = RecordingStorageError::new(
            RecordingStorageOperation::MarkMcapIncomplete,
            RecordingStorageFailure::UnknownHandle {
                handle: RecordingStorageHandle::new(77),
            },
        );
        let transition = core.note_storage_cleanup_failure(
            ChannelId::DerivedMcap,
            FailureCategory::RecordingDerivedOutput,
            &derived_cleanup,
        );
        assert!(!transition.publish);
        assert_eq!(
            core.channels()
                .failure(ChannelId::DerivedMcap)
                .map(|failure| failure.message.as_str()),
            Some("primary mcap finish failed")
        );
        assert_eq!(
            core.stats().failure.as_deref(),
            Some("primary mcap finish failed")
        );

        let piezo_cleanup = RecordingStorageError::new(
            RecordingStorageOperation::PreservePiezoSpool,
            RecordingStorageFailure::Finalization {
                source: RecordingStorageSourceError::new(std::io::Error::other(
                    "preserve cleanup failed",
                )),
            },
        );
        let piezo_message = piezo_cleanup.to_string();
        let transition = core.note_storage_cleanup_failure(
            ChannelId::PiezoSpool,
            FailureCategory::PiezoSpool,
            &piezo_cleanup,
        );
        assert!(transition.publish);
        assert_eq!(
            core.channels()
                .failure(ChannelId::PiezoSpool)
                .map(|failure| failure.message.as_str()),
            Some(piezo_message.as_str())
        );
        assert_eq!(
            core.channels()
                .failure(ChannelId::PiezoSpool)
                .map(|failure| failure.category),
            Some(FailureCategory::PiezoSpool)
        );
        assert!(!core.channels().is_failed(ChannelId::RawEvidence));
        assert_eq!(
            core.channels()
                .failure(ChannelId::DerivedMcap)
                .map(|failure| failure.message.as_str()),
            Some("primary mcap finish failed")
        );
        assert_eq!(core.stats().raw.phase(), RawTrialPhase::Active);
        assert_eq!(core.runtime().active_raw_epoch(), Some(epoch));
        assert!(core.runtime().is_requested());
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
