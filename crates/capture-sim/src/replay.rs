use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::PathBuf,
    time::Duration,
};

use native_replay::replay_core::{
    OutputError, OutputLimits, OutputPacketKind, OutputQueue, ReplayBatch, ReplayBatchStep,
    ReplayControlAction, ReplayControlEvent, ReplayCore, ReplayCoreInit, ReplayError,
    ReplayExportChildError, ReplayExportCompletion, ReplayExportLifecycle, ReplayExportRequest,
    ReplayFrame, ReplayIndexPoll, ReplayPacingDecision, ReplayPort, ReplayPortCause,
    ReplayPortError, ReplayPreviewStats, ReplayRelocationProbe, ReplayTime, ReplayWaitKind,
    ReplayWaitPlan,
};
use native_replay::replay_protocol::{
    self as protocol, DiagnosticCategory, ReplayCommand, ReplayOperation, VisualizationSettings,
    wire,
};
use native_replay::{LvdtReplayTimeline, ReplayStepTargets};
use native_stream_types::{NativeEvent, NativeTrigger};

use crate::clock::{SimDuration, SimTime, WakeAt};
use crate::kernel::{ActorId, MessageId, WakeId, WakeReason};
use crate::plan::{FaultSpec, ReplayFault};
use crate::rng::{DetRng, RngDomain, RngStream, SimSeed};
use crate::runner::{MAX_RUN_OUTPUT_BYTES, ScenarioContext, SimulationError, SimulationEvent};
use crate::scenarios::Simulation;
use crate::trace::{
    ReplayCommandOutcome, ReplayDecodeFaultKind, ReplayExportTracePhase, ReplayFinalizationOutcome,
    ReplayLifecycleState, ReplayOperationTrace, ReplayOutputFailureKind, ReplayOutputTraceEvent,
    ReplayOutputTraceKind, ReplayTraceEvent, TraceEventKind,
};

const CLIENT: ActorId = ActorId::new(101);
const WORKER: ActorId = ActorId::new(102);
const EXPORT: ActorId = ActorId::new(103);
const OUTPUT: ActorId = ActorId::new(104);
const SESSION_A_GENERATION: u64 = 7;
const SESSION_B_GENERATION: u64 = 8;
const SESSION_B_END_US: u64 = 49_999;
const SESSION_B_FAULT_ORDINAL: u32 = 101;
const EXPORT_COMPLETION_DELAY_NS: u64 = 12_000_000;
const NORMAL_OUTPUT_DELAY_NS: u64 = 2_000_000;
const SLOW_CONSUMER_DELAY_NS: u64 = 20_000_000;
const MAX_EXPORT_PIXELS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutputProfile {
    Normal,
    SlowConsumer,
    Stalled,
    BrokenPipe,
    QueueFull,
}

impl OutputProfile {
    fn limits(self) -> OutputLimits {
        match self {
            Self::Normal | Self::SlowConsumer | Self::BrokenPipe => OutputLimits::default(),
            Self::Stalled => OutputLimits {
                drain_timeout: Duration::from_millis(25),
                ..OutputLimits::default()
            },
            Self::QueueFull => OutputLimits {
                control_count_limit: 1,
                control_byte_limit: 4096,
                ..OutputLimits::default()
            },
        }
    }

    fn wake_delay_ns(self) -> u64 {
        match self {
            Self::SlowConsumer => SLOW_CONSUMER_DELAY_NS,
            Self::Normal | Self::Stalled | Self::BrokenPipe | Self::QueueFull => {
                NORMAL_OUTPUT_DELAY_NS
            }
        }
    }
}

#[derive(Clone, Debug)]
struct SimRecordedBatch {
    events: Vec<NativeEvent>,
    triggers: Vec<NativeTrigger>,
    sensor_clock_us: u64,
}

struct SimSource {
    width: u32,
    height: u32,
    start_us: u64,
    end_us: u64,
    batches: Vec<SimRecordedBatch>,
    next_batch: usize,
    step_clocks: Vec<u64>,
    activity_on: Vec<u32>,
    activity_off: Vec<u32>,
}

impl SimSource {
    fn build(clocks: &[u64], width: u32, height: u32) -> Self {
        let mut batches = Vec::with_capacity(clocks.len());
        let mut previous_end = 0_u64;
        for (batch_index, last_us) in clocks.iter().copied().enumerate() {
            let base = if batch_index == 0 {
                0
            } else {
                previous_end.saturating_add(1)
            };
            let span = last_us.saturating_sub(base);
            let offsets = [0, span / 4, span / 2, last_us.saturating_sub(base)];
            let events = offsets
                .iter()
                .enumerate()
                .map(|(index, offset)| NativeEvent {
                    t_us: base.saturating_add(*offset),
                    x: ((batch_index * 7 + index * 3) % usize::try_from(width).unwrap_or(1)) as u16,
                    y: ((batch_index * 5 + index * 2) % usize::try_from(height).unwrap_or(1))
                        as u16,
                    on: index % 2 == 0,
                })
                .collect::<Vec<_>>();
            let triggers = vec![NativeTrigger {
                t_us: base.saturating_add(span / 3),
                id: batch_index as u8,
                rising: true,
            }];
            batches.push(SimRecordedBatch {
                events,
                triggers,
                sensor_clock_us: last_us,
            });
            previous_end = last_us;
        }
        let start_us = 0;
        let end_us = clocks.last().copied().unwrap_or(0);
        Self {
            width,
            height,
            start_us,
            end_us,
            batches,
            next_batch: 0,
            step_clocks: clocks.to_vec(),
            activity_on: vec![3, 5, 2, 1],
            activity_off: vec![1, 2, 5, 3],
        }
    }

    fn step_targets(&self, cursor_us: u64) -> ReplayStepTargets {
        let previous_us = self
            .step_clocks
            .iter()
            .copied()
            .filter(|clock| *clock < cursor_us)
            .max();
        let next_us = self
            .step_clocks
            .iter()
            .copied()
            .filter(|clock| *clock > cursor_us)
            .min();
        ReplayStepTargets {
            previous_us,
            next_us,
        }
    }
}

struct SimPreview {
    accumulation_ms: u32,
    batches_processed: u64,
    events_processed: u64,
    frames_built: u64,
    frame_pixel_bytes_built: u64,
    sensor_clock_us: Option<u64>,
}

impl SimPreview {
    fn new(accumulation_ms: u32) -> Self {
        Self {
            accumulation_ms,
            batches_processed: 0,
            events_processed: 0,
            frames_built: 0,
            frame_pixel_bytes_built: 0,
            sensor_clock_us: None,
        }
    }
}

struct SimRelocation {
    token: u64,
    matches: bool,
}

struct SimPort {
    source: SimSource,
    output: OutputQueue,
    preview: SimPreview,
    pending_events: Vec<ReplayTraceEvent>,
    pending_worker_messages: Vec<protocol::WorkerMessage>,
    pending_diagnostics: u32,
    spawned_export: Option<ReplayExportRequest>,
    pending_export: Option<ReplayExportRequest>,
    export_cancelled: bool,
    cancelled_request_id: Option<u64>,
    export_spawn_error: Option<String>,
    export_close_error: Option<String>,
    force_queue_full_once: bool,
    relocation: Option<SimRelocation>,
    relocation_override: Option<bool>,
    source_read_error: Option<String>,
    index_failure: Option<String>,
    activity_reported: bool,
    preview_update_failure: bool,
    last_frame_clock_us: u64,
}

impl SimPort {
    fn new(source: SimSource, profile: OutputProfile, accumulation_ms: u32) -> Self {
        Self {
            source,
            output: OutputQueue::new(profile.limits()),
            preview: SimPreview::new(accumulation_ms),
            pending_events: Vec::new(),
            pending_worker_messages: Vec::new(),
            pending_diagnostics: 0,
            spawned_export: None,
            pending_export: None,
            export_cancelled: false,
            cancelled_request_id: None,
            export_spawn_error: None,
            export_close_error: None,
            force_queue_full_once: false,
            relocation: None,
            relocation_override: None,
            source_read_error: None,
            index_failure: None,
            activity_reported: false,
            preview_update_failure: false,
            last_frame_clock_us: 0,
        }
    }

    fn push_output_enqueued(&mut self, kind: ReplayOutputTraceKind, bytes: u64) {
        self.pending_events.push(ReplayTraceEvent::Output {
            event: ReplayOutputTraceEvent::Enqueued {
                kind,
                bytes,
                control_count: self.output.queued_control_count() as u64,
                control_bytes: self.output.queued_control_bytes() as u64,
                frame_pending: self.output.has_frame(),
                piezo_pending: self.output.has_piezo(),
                lvdt_pending: self.output.has_lvdt(),
                dropped_frames: self.output.dropped_frames(),
            },
        });
    }

    fn push_output_discarded(&mut self) {
        self.pending_events.push(ReplayTraceEvent::Output {
            event: ReplayOutputTraceEvent::Discarded {
                control_count: self.output.queued_control_count() as u64,
                control_bytes: self.output.queued_control_bytes() as u64,
                frame_pending: self.output.has_frame(),
                piezo_pending: self.output.has_piezo(),
                lvdt_pending: self.output.has_lvdt(),
                dropped_frames: self.output.dropped_frames(),
            },
        });
    }

    fn push_output_failure(&mut self, kind: ReplayOutputFailureKind) {
        self.pending_events.push(ReplayTraceEvent::Output {
            event: ReplayOutputTraceEvent::Failed { failure: kind },
        });
    }

    fn output_failure_kind(error: &OutputError) -> ReplayOutputFailureKind {
        match error {
            OutputError::Failed(_) | OutputError::Closed => ReplayOutputFailureKind::Closed,
            OutputError::ControlQueueFull => ReplayOutputFailureKind::QueueFull,
            OutputError::ControlByteLimitExceeded => ReplayOutputFailureKind::ByteLimitExceeded,
        }
    }

    fn preview_stats_value(&self) -> ReplayPreviewStats {
        ReplayPreviewStats {
            batches_processed: self.preview.batches_processed,
            events_processed: self.preview.events_processed,
            frames_built: self.preview.frames_built,
            frame_pixel_bytes_built: self.preview.frame_pixel_bytes_built,
            retained_capacity_bytes: 0,
            maximum_frame_bytes: 0,
            accumulation_ms: self.preview.accumulation_ms,
            sensor_clock_us: self.preview.sensor_clock_us,
        }
    }
}

impl ReplayPort for SimPort {
    fn canonicalize_path(&mut self, path: &str) -> PathBuf {
        PathBuf::from(path)
    }

    fn read_batch(&mut self, batch: &mut ReplayBatch) -> Result<bool, ReplayPortError> {
        if let Some(error) = self.source_read_error.take() {
            return Err(ReplayPortError::ReadBatch(ReplayPortCause::message(error)));
        }
        let index = self.source.next_batch;
        let Some(source_batch) = self.source.batches.get(index) else {
            batch.events.clear();
            batch.triggers.clear();
            batch.sensor_clock_us = 0;
            return Ok(false);
        };
        let events = source_batch.events.clone();
        let triggers = source_batch.triggers.clone();
        let sensor_clock_us = source_batch.sensor_clock_us;
        self.source.next_batch = index.saturating_add(1);
        batch.events = events;
        batch.triggers = triggers;
        batch.sensor_clock_us = sensor_clock_us;
        Ok(true)
    }

    fn poll_index(&mut self) -> ReplayIndexPoll {
        let activity_changed = !self.activity_reported;
        self.activity_reported = true;
        ReplayIndexPoll {
            failure: self.index_failure.take(),
            activity_changed,
        }
    }

    fn index_now(&mut self) -> Result<(), ReplayPortError> {
        if let Some(error) = self.index_failure.take() {
            return Err(ReplayPortError::Index(ReplayPortCause::message(error)));
        }
        Ok(())
    }

    fn seek(&mut self, target_us: u64) -> Result<(), ReplayPortError> {
        self.source.next_batch = self
            .source
            .batches
            .iter()
            .position(|batch| batch.sensor_clock_us >= target_us)
            .unwrap_or(self.source.batches.len());
        Ok(())
    }

    fn step_targets(&self, cursor_us: u64) -> ReplayStepTargets {
        self.source.step_targets(cursor_us)
    }

    fn activity(&self) -> (&[u32], &[u32]) {
        (&self.source.activity_on, &self.source.activity_off)
    }

    fn probe_relocation(
        &mut self,
        requested_path: &str,
    ) -> Result<ReplayRelocationProbe, ReplayPortError> {
        if requested_path.contains("missing") {
            return Err(ReplayPortError::ProbeRelocation(ReplayPortCause::message(
                "No such file or directory (os error 2)",
            )));
        }
        let mismatch =
            self.relocation_override.take().unwrap_or(false) || requested_path.contains("mismatch");
        let token = 1;
        let source_path = PathBuf::from(requested_path);
        let source_label = requested_path.to_owned();
        self.relocation = Some(SimRelocation {
            token,
            matches: !mismatch,
        });
        let probes = ReplayRelocationProbe {
            token,
            width: if mismatch {
                self.source.width.saturating_add(1)
            } else {
                self.source.width
            },
            height: self.source.height,
            start_us: self.source.start_us,
            end_us: self.source.end_us,
            source_path,
            source_label,
        };
        Ok(probes)
    }

    fn seek_relocation(&mut self, token: u64, _cursor_us: u64) -> Result<(), ReplayPortError> {
        match self.relocation.as_ref() {
            Some(relocation) if relocation.token == token => Ok(()),
            _ => Err(ReplayPortError::SeekRelocation(ReplayPortCause::message(
                "relocation probe is missing",
            ))),
        }
    }

    fn commit_relocation(&mut self, token: u64) -> Result<(), ReplayPortError> {
        let Some(relocation) = self.relocation.as_ref() else {
            return Err(ReplayPortError::CommitRelocation(ReplayPortCause::message(
                "relocation probe is missing",
            )));
        };
        let relocation_token = relocation.token;
        let matches = relocation.matches;
        if relocation_token != token || !matches {
            return Err(ReplayPortError::CommitRelocation(ReplayPortCause::message(
                "relocation probe is invalid",
            )));
        }
        self.relocation = None;
        self.source.next_batch = 0;
        Ok(())
    }

    fn abort_relocation(&mut self, token: u64) {
        if self
            .relocation
            .as_ref()
            .is_some_and(|relocation| relocation.token == token)
        {
            self.relocation = None;
        }
    }

    fn preview_update(&mut self, batch: &mut ReplayBatch) -> Result<(), ReplayPortError> {
        if self.preview_update_failure {
            self.preview_update_failure = false;
            return Err(ReplayPortError::PreviewUpdate(ReplayPortCause::message(
                "synthetic preview update failure",
            )));
        }
        self.preview.batches_processed = self.preview.batches_processed.saturating_add(1);
        self.preview.events_processed = self
            .preview
            .events_processed
            .saturating_add(batch.events.len() as u64);
        self.preview.sensor_clock_us = Some(batch.sensor_clock_us);
        Ok(())
    }

    fn preview_frame(&mut self) -> Result<ReplayFrame, ReplayPortError> {
        self.preview.frames_built = self.preview.frames_built.saturating_add(1);
        let sensor_clock_us = self.preview.sensor_clock_us.unwrap_or(self.source.start_us);
        self.last_frame_clock_us = sensor_clock_us;
        let pixels =
            vec![u8::try_from(self.preview.frames_built % 3).unwrap_or(0); MAX_EXPORT_PIXELS];
        self.preview.frame_pixel_bytes_built = self
            .preview
            .frame_pixel_bytes_built
            .saturating_add(pixels.len() as u64);
        Ok(ReplayFrame {
            sequence: self.preview.frames_built,
            width: 2,
            height: 2,
            sensor_width: self.source.width,
            sensor_height: self.source.height,
            sensor_clock_us,
            pixels,
            build_time: Duration::from_micros(200 + (self.preview.frames_built % 5) * 10),
        })
    }

    fn preview_stats(&self) -> ReplayPreviewStats {
        self.preview_stats_value()
    }

    fn validate_preview_reset(&self) -> Result<(), ReplayPortError> {
        Ok(())
    }

    fn reset_preview(&mut self) -> Result<(), ReplayPortError> {
        self.preview.sensor_clock_us = None;
        self.preview.batches_processed = 0;
        self.preview.events_processed = 0;
        self.preview.frames_built = 0;
        self.preview.frame_pixel_bytes_built = 0;
        Ok(())
    }

    fn set_preview_accumulation_ms(&mut self, accumulation_ms: u32) -> Result<(), ReplayPortError> {
        self.preview.accumulation_ms = accumulation_ms;
        Ok(())
    }

    fn preview_retained_bytes(&self) -> usize {
        0
    }

    fn start_export(&mut self, request: ReplayExportRequest) -> Result<(), ReplayPortError> {
        if let Some(error) = self.export_spawn_error.take() {
            return Err(ReplayPortError::ExportStart(ReplayPortCause::message(
                error,
            )));
        }
        self.pending_export = Some(request.clone());
        self.spawned_export = Some(request);
        self.export_cancelled = false;
        self.cancelled_request_id = None;
        Ok(())
    }

    fn cancel_export(&mut self) {
        self.export_cancelled = true;
        self.cancelled_request_id = self
            .pending_export
            .as_ref()
            .map(|request| request.request_id);
    }

    fn join_export(&mut self) -> Result<(), ReplayPortError> {
        self.pending_export = None;
        self.export_cancelled = false;
        self.cancelled_request_id = None;
        if let Some(error) = self.export_close_error.take() {
            Err(ReplayPortError::ExportJoin(ReplayPortCause::message(error)))
        } else {
            Ok(())
        }
    }

    fn poll_export(&mut self) -> Result<Option<ReplayExportCompletion>, ReplayPortError> {
        Ok(None)
    }

    fn send_control(&mut self, packet: Vec<u8>) -> Result<(), ReplayPortError> {
        if self.force_queue_full_once {
            self.force_queue_full_once = false;
            self.push_output_failure(ReplayOutputFailureKind::QueueFull);
            return Err(ReplayPortError::SendControl(ReplayPortCause::message(
                "protocol control output queue is full",
            )));
        }
        let decoded = protocol::decode_worker_message(&packet).ok();
        let bytes = packet.len() as u64;
        match self.output.enqueue_control(packet) {
            Ok(()) => {
                self.push_output_enqueued(ReplayOutputTraceKind::Control, bytes);
                if let Some(message) = decoded {
                    if matches!(&message, &protocol::WorkerMessage::Diagnostics(_)) {
                        self.pending_diagnostics = self.pending_diagnostics.saturating_add(1);
                    } else if matches!(&message, &protocol::WorkerMessage::ReplayResult { .. }) {
                        self.pending_worker_messages.push(message);
                    }
                }
                Ok(())
            }
            Err(error) => {
                let kind = Self::output_failure_kind(&error);
                self.push_output_failure(kind);
                Err(ReplayPortError::SendControl(ReplayPortCause::new(error)))
            }
        }
    }

    fn send_frame(&mut self, packet: Vec<u8>) -> Result<(), ReplayPortError> {
        let bytes = packet.len() as u64;
        match self.output.offer_frame(packet) {
            Ok(()) => {
                self.push_output_enqueued(ReplayOutputTraceKind::Frame, bytes);
                Ok(())
            }
            Err(error) => {
                let kind = Self::output_failure_kind(&error);
                self.push_output_failure(kind);
                Err(ReplayPortError::SendFrame(ReplayPortCause::new(error)))
            }
        }
    }

    fn send_piezo(&mut self, packet: Vec<u8>) -> Result<(), ReplayPortError> {
        let bytes = packet.len() as u64;
        match self.output.offer_piezo(packet) {
            Ok(()) => {
                self.push_output_enqueued(ReplayOutputTraceKind::Piezo, bytes);
                Ok(())
            }
            Err(error) => {
                let kind = Self::output_failure_kind(&error);
                self.push_output_failure(kind);
                Err(ReplayPortError::SendPiezo(ReplayPortCause::new(error)))
            }
        }
    }

    fn send_lvdt(&mut self, packet: Vec<u8>) -> Result<(), ReplayPortError> {
        let bytes = packet.len() as u64;
        match self.output.offer_lvdt(packet) {
            Ok(()) => {
                self.push_output_enqueued(ReplayOutputTraceKind::Lvdt, bytes);
                Ok(())
            }
            Err(error) => {
                let kind = Self::output_failure_kind(&error);
                self.push_output_failure(kind);
                Err(ReplayPortError::SendLvdt(ReplayPortCause::new(error)))
            }
        }
    }

    fn discard_frame(&mut self) {
        self.output.discard_frame();
        self.push_output_discarded();
    }

    fn output_failure(&self) -> Option<String> {
        self.output.failed().map(str::to_owned)
    }

    fn output_dropped_frames(&self) -> u64 {
        self.output.dropped_frames()
    }
}

#[derive(Clone)]
enum ScriptAction {
    Command(wire::CommandKind),
    Display {
        request_id: u64,
        target_fps: u16,
        accumulation_ms: u32,
    },
    Replay {
        request_id: u64,
        generation_delta: u64,
        operation: ReplayOperation,
    },
    ReplayRelocate {
        request_id: u64,
        input_path: String,
    },
    ExportCancel {
        request_id: u64,
    },
    Malformed {
        kind: ReplayDecodeFaultKind,
    },
    Repeated(Box<ScriptAction>),
}

struct ScriptStep {
    ordinal: u32,
    delay_ns: u64,
    action: ScriptAction,
}

#[derive(Clone)]
struct ClientPacketMeta {
    bytes: Vec<u8>,
    decode_fault: Option<ReplayDecodeFaultKind>,
    command: Option<(u64, ReplayOperationTrace)>,
}

#[derive(Clone)]
struct ExportDelivery {
    completion: ReplayExportCompletion,
    phase: ReplayExportTracePhase,
}

enum PendingDispatch {
    OutputFailure {
        sequence: u64,
        generation: u64,
        message: String,
    },
    ExportCompletion {
        sequence: u64,
        generation: u64,
        delivery: ExportDelivery,
    },
}

enum SessionError {
    Simulation(SimulationError),
    Fatal(String),
}

impl SessionError {
    fn from_replay(error: ReplayError) -> Self {
        Self::Fatal(error.to_string())
    }

    fn from_protocol(error: protocol::ReplayProtocolError) -> Self {
        Self::Fatal(error.to_string())
    }
}

impl From<SimulationError> for SessionError {
    fn from(error: SimulationError) -> Self {
        Self::Simulation(error)
    }
}

struct ActiveExportTask {
    request: ReplayExportRequest,
    fault: Option<ReplayFault>,
}

struct ReplaySessionSpec {
    generation: u64,
    source: SimSource,
    output_profile: OutputProfile,
    accumulation_ms: u32,
    playback_loop: bool,
    script: VecDeque<ScriptStep>,
    start_time: SimTime,
    initial_fault: Option<ReplayFault>,
}

struct ReplaySession {
    generation: u64,
    trace_actor: ActorId,
    core: ReplayCore,
    port: SimPort,
    output_profile: OutputProfile,
    script: VecDeque<ScriptStep>,
    client_wake: Option<WakeId>,
    worker_wake: Option<WakeId>,
    output_wake: Option<WakeId>,
    export_wake: Option<WakeId>,
    active_export: Option<ActiveExportTask>,
    pending_controls: VecDeque<ReplayControlEvent>,
    command_operations: BTreeMap<u64, ReplayOperationTrace>,
    outbound: Vec<PendingDispatch>,
    pending_export_fault: Option<ReplayFault>,
    generation_delta: u64,
    force_duplicate_next: bool,
    packet_fault_override: Option<ReplayDecodeFaultKind>,
    stall_initial_deadline: Option<ReplayTime>,
    writer_failure_override: Option<OutputProfile>,
    next_output_signal: u64,
    start_time: SimTime,
    stopped: bool,
    finalizing: bool,
    finalized: bool,
    final_error: Option<String>,
    output_failed_final: bool,
    frames_emitted: u64,
    diagnostics_published: u64,
    exports_started: u64,
    exports_completed: u64,
    decode_rejections: u64,
    faults_applied: u64,
    last_diagnostics_sequence_emitted: u64,
}

fn now_replay(context: &ScenarioContext<'_>) -> ReplayTime {
    ReplayTime::from_nanoseconds(context.now().nanoseconds())
}

fn source_a() -> SimSource {
    let clocks = (0..10_u64)
        .map(|index| 19_999 + index * 20_000)
        .collect::<Vec<_>>();
    SimSource::build(&clocks, 64, 48)
}

fn source_b() -> SimSource {
    let clocks = vec![9_999, 29_999, SESSION_B_END_US];
    SimSource::build(&clocks, 64, 48)
}

fn operation_trace_of(operation: &ReplayOperation) -> ReplayOperationTrace {
    match operation {
        ReplayOperation::SetPlayback { .. } => ReplayOperationTrace::SetPlayback,
        ReplayOperation::SetRate { .. } => ReplayOperationTrace::SetRate,
        ReplayOperation::Seek { .. } => ReplayOperationTrace::Seek,
        ReplayOperation::StepBackward { .. } => ReplayOperationTrace::StepBackward,
        ReplayOperation::StepForward { .. } => ReplayOperationTrace::StepForward,
        ReplayOperation::SetInPoint { .. } => ReplayOperationTrace::SetInPoint,
        ReplayOperation::SetOutPoint { .. } => ReplayOperationTrace::SetOutPoint,
        ReplayOperation::SetRange { .. } => ReplayOperationTrace::SetRange,
        ReplayOperation::SelectRange { .. } => ReplayOperationTrace::SelectRange,
        ReplayOperation::SetFilters { .. } => ReplayOperationTrace::SetFilters,
        ReplayOperation::SetBypass { .. } => ReplayOperationTrace::SetBypass,
        ReplayOperation::ResetFilters { .. } => ReplayOperationTrace::ResetFilters,
        ReplayOperation::ExportClip { .. } => ReplayOperationTrace::ExportClip,
        ReplayOperation::SetPlaybackLoop { .. } => ReplayOperationTrace::SetPlaybackLoop,
        ReplayOperation::RelocateSource => ReplayOperationTrace::RelocateSource,
    }
}

fn session_a_script() -> VecDeque<ScriptStep> {
    let mut steps = Vec::new();
    let mut ordinal = 1_u32;
    let mut add = |delay_ns: u64, action: ScriptAction| {
        steps.push(ScriptStep {
            ordinal,
            delay_ns,
            action,
        });
        ordinal += 1;
    };
    add(
        1_000_000,
        ScriptAction::Malformed {
            kind: ReplayDecodeFaultKind::Malformed,
        },
    );
    add(
        1_000_000,
        ScriptAction::Malformed {
            kind: ReplayDecodeFaultKind::Truncated,
        },
    );
    add(
        1_000_000,
        ScriptAction::Malformed {
            kind: ReplayDecodeFaultKind::Oversized,
        },
    );
    add(
        1_000_000,
        ScriptAction::Malformed {
            kind: ReplayDecodeFaultKind::UnknownEnum,
        },
    );
    add(
        1_000_000,
        ScriptAction::Replay {
            request_id: 5,
            generation_delta: 1,
            operation: ReplayOperation::Seek {
                sensor_time_us: 10_000,
            },
        },
    );
    add(
        1_000_000,
        ScriptAction::Repeated(Box::new(ScriptAction::Display {
            request_id: 2,
            target_fps: 60,
            accumulation_ms: 100,
        })),
    );
    add(
        1_000_000,
        ScriptAction::Replay {
            request_id: 7,
            generation_delta: 0,
            operation: ReplayOperation::SetFilters {
                filters: vec![event_filters::FilterSpec::Polarity {
                    include_on: true,
                    include_off: false,
                }],
                preserve_original_events: true,
            },
        },
    );
    add(
        1_000_000,
        ScriptAction::Replay {
            request_id: 8,
            generation_delta: 0,
            operation: ReplayOperation::SetBypass {
                bypassed: true,
                preserve_original_events: true,
            },
        },
    );
    add(
        1_000_000,
        ScriptAction::Replay {
            request_id: 9,
            generation_delta: 0,
            operation: ReplayOperation::ResetFilters {
                preserve_original_events: true,
            },
        },
    );
    add(
        1_000_000,
        ScriptAction::Replay {
            request_id: 10,
            generation_delta: 0,
            operation: ReplayOperation::SetRate { rate: 2.0 },
        },
    );
    add(
        1_000_000,
        ScriptAction::Replay {
            request_id: 11,
            generation_delta: 0,
            operation: ReplayOperation::SetInPoint {
                sensor_time_us: 20_000,
            },
        },
    );
    add(
        1_000_000,
        ScriptAction::Replay {
            request_id: 12,
            generation_delta: 0,
            operation: ReplayOperation::SetOutPoint {
                end_us_exclusive: 100_000,
            },
        },
    );
    add(
        1_000_000,
        ScriptAction::Replay {
            request_id: 13,
            generation_delta: 0,
            operation: ReplayOperation::SetPlaybackLoop { enabled: true },
        },
    );
    add(
        1_000_000,
        ScriptAction::Replay {
            request_id: 14,
            generation_delta: 0,
            operation: ReplayOperation::Seek {
                sensor_time_us: 50_000,
            },
        },
    );
    add(
        1_000_000,
        ScriptAction::Replay {
            request_id: 15,
            generation_delta: 0,
            operation: ReplayOperation::ExportClip {
                start_us: 0,
                end_us_exclusive: 100_000,
                clip_mode: wire::ClipExportMode::OriginalEvents,
                output_path: Some("/sim/clip-original.mcap".to_owned()),
                filters: Vec::new(),
            },
        },
    );
    add(1_000_000, ScriptAction::ExportCancel { request_id: 15 });
    add(
        20_000_000,
        ScriptAction::Replay {
            request_id: 17,
            generation_delta: 0,
            operation: ReplayOperation::ExportClip {
                start_us: 0,
                end_us_exclusive: 100_000,
                clip_mode: wire::ClipExportMode::FilteredDerived,
                output_path: Some("/sim/clip-derived.mcap".to_owned()),
                filters: vec![event_filters::FilterSpec::Polarity {
                    include_on: true,
                    include_off: false,
                }],
            },
        },
    );
    add(
        20_000_000,
        ScriptAction::Replay {
            request_id: 18,
            generation_delta: 0,
            operation: ReplayOperation::ExportClip {
                start_us: 0,
                end_us_exclusive: 100_000,
                clip_mode: wire::ClipExportMode::FilteredDerived,
                output_path: Some("/sim/clip-unfiltered.mcap".to_owned()),
                filters: Vec::new(),
            },
        },
    );
    add(
        1_000_000,
        ScriptAction::Replay {
            request_id: 19,
            generation_delta: 0,
            operation: ReplayOperation::ExportClip {
                start_us: 0,
                end_us_exclusive: 100_000,
                clip_mode: wire::ClipExportMode::OriginalEvents,
                output_path: Some("/sim/disk-failure.mcap".to_owned()),
                filters: Vec::new(),
            },
        },
    );
    add(
        1_000_000,
        ScriptAction::Replay {
            request_id: 20,
            generation_delta: 0,
            operation: ReplayOperation::ExportClip {
                start_us: 0,
                end_us_exclusive: 100_000,
                clip_mode: wire::ClipExportMode::OriginalEvents,
                output_path: Some("/sim/second-active.mcap".to_owned()),
                filters: Vec::new(),
            },
        },
    );
    add(
        20_000_000,
        ScriptAction::ReplayRelocate {
            request_id: 21,
            input_path: "/sim/mismatch.mcap".to_owned(),
        },
    );
    add(
        1_000_000,
        ScriptAction::ReplayRelocate {
            request_id: 22,
            input_path: "/sim/relocated.mcap".to_owned(),
        },
    );
    add(
        1_000_000,
        ScriptAction::Command(wire::CommandKind::PausePreview),
    );
    add(
        1_000_000,
        ScriptAction::Command(wire::CommandKind::ResumePreview),
    );
    add(
        1_000_000,
        ScriptAction::Command(wire::CommandKind::StartRecording),
    );
    add(
        1_000_000,
        ScriptAction::Display {
            request_id: 3,
            target_fps: 240,
            accumulation_ms: 25,
        },
    );
    add(
        1_000_000,
        ScriptAction::Replay {
            request_id: 27,
            generation_delta: 0,
            operation: ReplayOperation::SetPlayback { playing: false },
        },
    );
    add(
        1_000_000,
        ScriptAction::Replay {
            request_id: 28,
            generation_delta: 0,
            operation: ReplayOperation::SetPlayback { playing: true },
        },
    );
    add(
        1_000_000,
        ScriptAction::Replay {
            request_id: 29,
            generation_delta: 0,
            operation: ReplayOperation::ExportClip {
                start_us: 0,
                end_us_exclusive: 100_000,
                clip_mode: wire::ClipExportMode::OriginalEvents,
                output_path: Some("/sim/clip-final.mcap".to_owned()),
                filters: Vec::new(),
            },
        },
    );
    add(
        20_000_000,
        ScriptAction::Replay {
            request_id: 30,
            generation_delta: 0,
            operation: ReplayOperation::SetRange {
                start_us: 0,
                end_us_exclusive: 200_000,
            },
        },
    );
    add(
        1_000_000,
        ScriptAction::Replay {
            request_id: 31,
            generation_delta: 0,
            operation: ReplayOperation::Seek { sensor_time_us: 0 },
        },
    );
    add(
        400_000_000,
        ScriptAction::Command(wire::CommandKind::Shutdown),
    );
    steps.into_iter().collect()
}

fn session_b_script() -> VecDeque<ScriptStep> {
    let steps = vec![
        ScriptStep {
            ordinal: 102,
            delay_ns: 1_000_000,
            action: ScriptAction::Replay {
                request_id: 102,
                generation_delta: 0,
                operation: ReplayOperation::SetRate { rate: 2.0 },
            },
        },
        ScriptStep {
            ordinal: 103,
            delay_ns: 2_000_000,
            action: ScriptAction::Replay {
                request_id: 103,
                generation_delta: 0,
                operation: ReplayOperation::SetRange {
                    start_us: 0,
                    end_us_exclusive: 50_000,
                },
            },
        },
        ScriptStep {
            ordinal: 104,
            delay_ns: 120_000_000,
            action: ScriptAction::Command(wire::CommandKind::Shutdown),
        },
    ];
    steps.into_iter().collect()
}

fn replay_protocol_message(error: protocol::ReplayProtocolError) -> String {
    error.to_string()
}

fn malformed_packet(kind: ReplayDecodeFaultKind) -> Result<Vec<u8>, String> {
    match kind {
        ReplayDecodeFaultKind::Malformed => {
            let mut bytes = 16_u32.to_le_bytes().to_vec();
            bytes.extend_from_slice(&[0_u8; 16]);
            Ok(bytes)
        }
        ReplayDecodeFaultKind::Truncated => {
            let mut bytes = 20_u32.to_le_bytes().to_vec();
            bytes.extend_from_slice(&[0_u8; 8]);
            Ok(bytes)
        }
        ReplayDecodeFaultKind::Oversized => {
            let mut bytes = ((4 * 1024 * 1024 + 1) as u32).to_le_bytes().to_vec();
            bytes.extend_from_slice(&[0_u8; 8]);
            Ok(bytes)
        }
        ReplayDecodeFaultKind::UnknownEnum => {
            protocol::encode_command(wire::CommandKind(250)).map_err(replay_protocol_message)
        }
        ReplayDecodeFaultKind::UnsupportedPayload => {
            let mut bytes = 16_u32.to_le_bytes().to_vec();
            bytes.extend_from_slice(b"PCAP");
            bytes.extend_from_slice(&[0_u8; 8]);
            Ok(bytes)
        }
    }
}

impl ReplaySession {
    fn new(spec: ReplaySessionSpec) -> Result<Self, String> {
        let ReplaySessionSpec {
            generation,
            source,
            output_profile,
            accumulation_ms,
            playback_loop,
            script,
            start_time,
            initial_fault,
        } = spec;
        let source_path_label = if generation == SESSION_A_GENERATION {
            "/sim/source-a.mcap".to_owned()
        } else {
            "/sim/source-b.mcap".to_owned()
        };
        let init = ReplayCoreInit {
            generation,
            source_path: PathBuf::from(&source_path_label),
            source_label: source_path_label,
            width: source.width,
            height: source.height,
            start_us: source.start_us,
            end_us: source.end_us,
            playback_start_us: source.start_us,
            playback_end_us: source.end_us,
            selection: event_filters::PlaybackSelection::Empty,
            playback_loop,
            visualization: VisualizationSettings {
                target_fps: 120,
                accumulation_ms,
                ..VisualizationSettings::default()
            },
            preview_fps: 120.0,
            accumulation_ms,
            piezo_samples: Vec::new(),
            lvdt_timeline: LvdtReplayTimeline::default(),
            now: ReplayTime::from_nanoseconds(start_time.nanoseconds()),
        };
        let core = ReplayCore::new(init).map_err(|error| error.to_string())?;
        let port = SimPort::new(source, output_profile, accumulation_ms);
        let trace_actor = if generation == SESSION_A_GENERATION {
            WORKER
        } else {
            ActorId::new(202)
        };
        Ok(Self {
            generation,
            trace_actor,
            core,
            port,
            output_profile,
            script,
            client_wake: None,
            worker_wake: None,
            output_wake: None,
            export_wake: None,
            active_export: None,
            pending_controls: VecDeque::new(),
            command_operations: BTreeMap::new(),
            outbound: Vec::new(),
            pending_export_fault: initial_fault.filter(|fault| {
                matches!(
                    *fault,
                    ReplayFault::DiskFailure
                        | ReplayFault::ExportTimeout
                        | ReplayFault::LateCompletion
                )
            }),
            generation_delta: 0,
            force_duplicate_next: false,
            packet_fault_override: None,
            stall_initial_deadline: None,
            writer_failure_override: None,
            next_output_signal: 1,
            start_time,
            stopped: false,
            finalizing: false,
            finalized: false,
            final_error: None,
            output_failed_final: false,
            frames_emitted: 0,
            diagnostics_published: 0,
            exports_started: 0,
            exports_completed: 0,
            decode_rejections: 0,
            faults_applied: 0,
            last_diagnostics_sequence_emitted: 0,
        })
    }

    fn record_trace(
        &self,
        context: &mut ScenarioContext<'_>,
        event: ReplayTraceEvent,
    ) -> Result<(), SimulationError> {
        context.record_event(TraceEventKind::Replay {
            actor: self.trace_actor,
            event,
        })
    }

    fn record_lifecycle(
        &self,
        context: &mut ScenarioContext<'_>,
        state: ReplayLifecycleState,
    ) -> Result<(), SimulationError> {
        self.record_trace(context, ReplayTraceEvent::Lifecycle { state })
    }

    fn schedule_worker_wake(
        &mut self,
        context: &mut ScenarioContext<'_>,
        deadline: ReplayTime,
        _kind: ReplayWaitKind,
    ) -> Result<(), SimulationError> {
        if let Some(previous) = self.worker_wake.take() {
            let _ = context.cancel_wake(previous)?;
        }
        let now = context.now();
        let deadline_ns = deadline.nanoseconds().max(now.nanoseconds());
        let wake_at = WakeAt::new(SimTime::from_nanoseconds(deadline_ns));
        let wake_id = context.schedule_wake(WORKER, wake_at, WakeReason::ReplayWorkerDeadline)?;
        self.worker_wake = Some(wake_id);
        Ok(())
    }

    fn schedule_output_wake(
        &mut self,
        context: &mut ScenarioContext<'_>,
        deadline: SimTime,
    ) -> Result<(), SimulationError> {
        if let Some(previous) = self.output_wake.take() {
            let _ = context.cancel_wake(previous)?;
        }
        let now = context.now();
        let wake_at = WakeAt::new(deadline.max(now));
        let wake_id = context.schedule_wake(OUTPUT, wake_at, WakeReason::ReplayOutputWrite)?;
        self.output_wake = Some(wake_id);
        Ok(())
    }

    fn schedule_export_wake(
        &mut self,
        context: &mut ScenarioContext<'_>,
        request_id: u64,
    ) -> Result<(), SimulationError> {
        if let Some(previous) = self.export_wake.take() {
            let _ = context.cancel_wake(previous)?;
        }
        let delay = SimDuration::from_nanoseconds(EXPORT_COMPLETION_DELAY_NS);
        let wake_at = context.wake_at_after(delay)?;
        let wake_id = context.schedule_wake(EXPORT, wake_at, WakeReason::ReplayExportComplete)?;
        self.export_wake = Some(wake_id);
        let _ = request_id;
        Ok(())
    }

    fn flush_port_events(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let events = std::mem::take(&mut self.port.pending_events);
        for event in events {
            self.record_trace(context, event)?;
        }
        let messages = std::mem::take(&mut self.port.pending_worker_messages);
        for message in messages {
            if let protocol::WorkerMessage::ReplayResult {
                request_id,
                outcome,
                ..
            } = message
            {
                let outcome_trace = if outcome == wire::ReplayAnalysisOutcomeKind::Applied
                    || outcome == wire::ReplayAnalysisOutcomeKind::Exported
                {
                    ReplayCommandOutcome::Applied
                } else if outcome == wire::ReplayAnalysisOutcomeKind::Rejected {
                    ReplayCommandOutcome::Rejected
                } else {
                    ReplayCommandOutcome::Failed
                };
                if let Some(operation) = self.command_operations.get(&request_id).copied() {
                    self.record_trace(
                        context,
                        ReplayTraceEvent::CommandOutcome {
                            sequence: request_id,
                            operation,
                            outcome: outcome_trace,
                        },
                    )?;
                }
            }
        }
        let pending_diagnostics = self.port.pending_diagnostics;
        self.port.pending_diagnostics = 0;
        if pending_diagnostics > 0 {
            let current = self.core.diagnostic_sequence;
            let start = current.saturating_sub(u64::from(pending_diagnostics).saturating_sub(1));
            for offset in 0..pending_diagnostics {
                let sequence = start + u64::from(offset);
                if sequence > self.last_diagnostics_sequence_emitted {
                    self.last_diagnostics_sequence_emitted = sequence;
                    self.diagnostics_published = self.diagnostics_published.saturating_add(1);
                    self.record_trace(
                        context,
                        ReplayTraceEvent::Diagnostics {
                            sequence,
                            total_events: self.core.total_events,
                            total_triggers: self.core.total_triggers,
                        },
                    )?;
                }
            }
        }
        if self.output_wake.is_none()
            && !self.port.output.is_empty()
            && !self.finalized
            && self.port.output.failed().is_none()
        {
            let deadline = context
                .now()
                .checked_add(SimDuration::from_nanoseconds(
                    self.output_profile.wake_delay_ns(),
                ))
                .unwrap_or(SimTime::MAX);
            self.schedule_output_wake(context, deadline)?;
        }
        Ok(())
    }

    fn step<T>(
        &mut self,
        context: &mut ScenarioContext<'_>,
        action: impl FnOnce(&mut ReplayCore, &mut SimPort) -> Result<T, ReplayError>,
    ) -> Result<T, SessionError> {
        let events_before = self.core.total_events;
        let triggers_before = self.core.total_triggers;
        let result = action(&mut self.core, &mut self.port);
        self.flush_port_events(context)?;
        let events = self.core.total_events.saturating_sub(events_before);
        let triggers = self.core.total_triggers.saturating_sub(triggers_before);
        if events > 0 || triggers > 0 {
            self.record_trace(
                context,
                ReplayTraceEvent::BatchAccepted {
                    events,
                    triggers,
                    sensor_clock_us: self.core.batch.sensor_clock_us,
                    cursor_us: self.core.timeline.cursor_us,
                },
            )?;
            if !self.core.filters.filters_bypassed()
                && let Some(counts) = self.core.filters.filter_counts()
            {
                self.record_trace(
                    context,
                    ReplayTraceEvent::FilterApplied {
                        input_events: counts.input_count,
                        retained_events: counts.retained_count,
                        bypassed: false,
                    },
                )?;
            }
        }
        result.map_err(SessionError::from_replay)
    }

    fn emit_frame(&mut self, context: &mut ScenarioContext<'_>) -> Result<(), SessionError> {
        let now = now_replay(context);
        let immediate =
            self.core.immediate == native_replay::replay_core::ImmediateFrame::Requested;
        let interval_ns = u64::try_from(self.core.frame_interval.as_nanos()).unwrap_or(u64::MAX);
        self.step(context, |core, port| core.emit_frame(port, now))?;
        self.frames_emitted = self.frames_emitted.saturating_add(1);
        let dropped = self.port.output.dropped_frames();
        let clock = self.port.last_frame_clock_us;
        self.record_trace(
            context,
            ReplayTraceEvent::FrameEmitted {
                sensor_clock_us: clock,
                immediate,
                frame_interval_ns: interval_ns,
                dropped_frames: dropped,
            },
        )?;
        Ok(())
    }

    fn run_pacing_loop(&mut self, context: &mut ScenarioContext<'_>) -> Result<bool, SessionError> {
        loop {
            let now = now_replay(context);
            let decision = self.step(context, |core, port| core.pacing_step(port, now))?;
            match decision {
                ReplayPacingDecision::Ready => {
                    self.step(context, |core, port| core.finish_pacing(port, now))?;
                    return Ok(false);
                }
                ReplayPacingDecision::FrameDue => {
                    self.emit_frame(context)?;
                }
                ReplayPacingDecision::Interrupted => {
                    self.core.clear_staged_batch();
                    return Ok(false);
                }
                ReplayPacingDecision::Wait { deadline, kind } => {
                    self.schedule_worker_wake(context, deadline, kind)?;
                    return Ok(true);
                }
            }
        }
    }

    fn pump_worker(&mut self, context: &mut ScenarioContext<'_>) -> Result<(), SessionError> {
        loop {
            let now = now_replay(context);
            self.step(context, |core, port| {
                core.publish_due_diagnostics(port, now)
            })?;
            let loop_before = self.core.should_loop_now();
            self.step(context, |core, port| core.handle_loop_restart(port, now))?;
            if loop_before {
                let start_us = self.core.timeline.cursor_us;
                self.record_trace(context, ReplayTraceEvent::LoopRestarted { start_us })?;
            }
            self.step(context, |core, port| core.poll_export(port))?;
            if let Some(failure) = self.step(context, |core, port| core.poll_index_failure(port))? {
                let message = format!("replay index failed: {failure}");
                self.step(context, |core, port| {
                    core.fail(port, DiagnosticCategory::Acquisition, &message)
                })?;
                self.stopped = true;
                return Ok(());
            }
            if let Some(error) = self.port.output.failed() {
                self.core.last_error = Some(error.to_owned());
                self.stopped = true;
                return Ok(());
            }
            while let Some(event) = self.pending_controls.pop_front() {
                let action = self.step(context, |core, port| {
                    core.handle_control_event(port, now, event)
                })?;
                self.collect_started_export(context)?;
                if let Some(request_id) = self.port.cancelled_request_id.take() {
                    self.record_trace(
                        context,
                        ReplayTraceEvent::Export {
                            request_id,
                            phase: ReplayExportTracePhase::CancelledRequested,
                        },
                    )?;
                }
                if action == ReplayControlAction::Stop {
                    self.stopped = true;
                    return Ok(());
                }
            }
            if self.core.has_staged_batch() {
                if self.run_pacing_loop(context)? {
                    return Ok(());
                }
            } else {
                if self.core.should_emit_frame(now) {
                    self.emit_frame(context)?;
                }
                if self.core.should_read_batch() {
                    let step = self.step(context, |core, port| core.begin_batch(port, now))?;
                    match step {
                        ReplayBatchStep::Skipped => continue,
                        ReplayBatchStep::Failed => {
                            self.stopped = true;
                            return Ok(());
                        }
                        ReplayBatchStep::Exhausted => {}
                        ReplayBatchStep::Staged => {
                            if self.run_pacing_loop(context)? {
                                return Ok(());
                            }
                        }
                    }
                }
            }
            self.core.normalize_after_batch();
            let now = now_replay(context);
            match self.core.wait_plan(now) {
                ReplayWaitPlan::Immediate => {
                    self.core.wake_counters.note_immediate_round();
                    continue;
                }
                ReplayWaitPlan::Until { deadline, kind } => {
                    self.schedule_worker_wake(context, deadline, kind)?;
                    return Ok(());
                }
                ReplayWaitPlan::Idle => return Ok(()),
            }
        }
    }

    fn collect_started_export(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SessionError> {
        let Some(request) = self.port.spawned_export.take() else {
            return Ok(());
        };
        let request_id = request.request_id;
        let fault = self.pending_export_fault.take();
        self.exports_started = self.exports_started.saturating_add(1);
        self.record_trace(
            context,
            ReplayTraceEvent::Export {
                request_id,
                phase: ReplayExportTracePhase::Started,
            },
        )?;
        self.schedule_export_wake(context, request_id)?;
        self.active_export = Some(ActiveExportTask { request, fault });
        Ok(())
    }

    fn drain_output(&mut self, context: &mut ScenarioContext<'_>) -> Result<(), SimulationError> {
        while let Some(packet) = self.port.output.next_packet() {
            let kind = match packet.kind {
                OutputPacketKind::Control => ReplayOutputTraceKind::Control,
                OutputPacketKind::Frame => ReplayOutputTraceKind::Frame,
                OutputPacketKind::Piezo => ReplayOutputTraceKind::Piezo,
                OutputPacketKind::Lvdt => ReplayOutputTraceKind::Lvdt,
            };
            let bytes = packet.bytes.len() as u64;
            self.record_trace(
                context,
                ReplayTraceEvent::Output {
                    event: ReplayOutputTraceEvent::Written { kind, bytes },
                },
            )?;
        }
        Ok(())
    }

    fn fail_output(
        &mut self,
        context: &mut ScenarioContext<'_>,
        kind: ReplayOutputFailureKind,
        detail: &str,
    ) -> Result<(), SessionError> {
        if self.port.output.failed().is_some() {
            return Ok(());
        }
        let message = format!("protocol output failed: {detail}");
        let recorded = self.port.output.record_failure(message);
        self.record_trace(
            context,
            ReplayTraceEvent::Output {
                event: ReplayOutputTraceEvent::Failed { failure: kind },
            },
        )?;
        if self.finalizing {
            self.output_failed_final = true;
            self.complete_finalization(context, true)?;
        } else {
            let sequence = self.next_output_signal;
            self.next_output_signal = self.next_output_signal.saturating_add(1);
            self.outbound.push(PendingDispatch::OutputFailure {
                sequence,
                generation: self.generation,
                message: recorded,
            });
        }
        Ok(())
    }

    fn handle_output_wake(
        &mut self,
        context: &mut ScenarioContext<'_>,
        wake_id: WakeId,
    ) -> Result<(), SessionError> {
        if self.output_wake == Some(wake_id) {
            self.output_wake = None;
        }
        let now = now_replay(context);
        let profile = if let Some(override_profile) = self.writer_failure_override.take() {
            self.output_profile = override_profile;
            override_profile
        } else {
            self.output_profile
        };
        match profile {
            OutputProfile::Stalled => {
                let stall_timeout = self.port.output.limits().stall_timeout;
                let initial = *self
                    .stall_initial_deadline
                    .get_or_insert_with(|| now.saturating_add(stall_timeout));
                let deadline = self.port.output.write_deadline(initial);
                if now >= deadline {
                    self.fail_output(
                        context,
                        ReplayOutputFailureKind::Stalled,
                        "protocol output stalled",
                    )?;
                    return Ok(());
                }
                self.schedule_output_wake(
                    context,
                    SimTime::from_nanoseconds(deadline.nanoseconds()),
                )?;
                return Ok(());
            }
            OutputProfile::BrokenPipe => {
                self.fail_output(
                    context,
                    ReplayOutputFailureKind::BrokenPipe,
                    "Broken pipe (os error 32)",
                )?;
                return Ok(());
            }
            OutputProfile::Normal | OutputProfile::SlowConsumer | OutputProfile::QueueFull => {}
        }
        self.drain_output(context)?;
        if self.finalizing {
            if self.port.output.failed().is_some() {
                self.output_failed_final = true;
                self.complete_finalization(context, true)?;
            } else if self.port.output.is_empty() {
                self.complete_finalization(context, false)?;
            } else {
                let deadline = context
                    .now()
                    .checked_add(SimDuration::from_nanoseconds(
                        self.output_profile.wake_delay_ns(),
                    ))
                    .unwrap_or(SimTime::MAX);
                self.schedule_output_wake(context, deadline)?;
            }
        } else if !self.port.output.is_empty() && self.output_wake.is_none() {
            let deadline = context
                .now()
                .checked_add(SimDuration::from_nanoseconds(
                    self.output_profile.wake_delay_ns(),
                ))
                .unwrap_or(SimTime::MAX);
            self.schedule_output_wake(context, deadline)?;
        }
        Ok(())
    }

    fn export_receipt(request: &ReplayExportRequest) -> protocol::ExportReceipt {
        let filtered = !request.filters.is_empty();
        let events_written = if filtered { 10 } else { 20 };
        let triggers_written = 5;
        protocol::ExportReceipt {
            input_path: request.input_path.to_string_lossy().into_owned(),
            input_device: 1,
            input_inode: 2,
            input_size_bytes: 4096,
            input_modified_ns: 3,
            input_capture_id: None,
            output_path: request.output_path.to_string_lossy().into_owned(),
            start_sensor_time_us: request.start_us,
            end_sensor_time_us_exclusive: u128::from(request.end_us_exclusive),
            clip_type: request.clip_mode.to_wire(),
            events_written,
            triggers_written,
            decoded_sensor_bytes: 1_000,
            output_payload_bytes: 2_000,
            output_file_bytes: 3_000,
            applied_filters_json: if filtered {
                "[{\"name\":\"PolarityFilter\"}]".to_owned()
            } else {
                "[]".to_owned()
            },
        }
    }

    fn handle_export_wake(
        &mut self,
        context: &mut ScenarioContext<'_>,
        wake_id: WakeId,
    ) -> Result<(), SessionError> {
        if self.export_wake == Some(wake_id) {
            self.export_wake = None;
        }
        let Some(task) = self.active_export.take() else {
            return Ok(());
        };
        let request = task.request;
        let request_id = request.request_id;
        let fault = task.fault;
        let cancelled = self.port.export_cancelled;
        self.port.pending_export = None;
        self.port.export_cancelled = false;
        self.port.cancelled_request_id = None;
        let output_path = request.output_path.to_string_lossy().into_owned();
        let (phase, outcome, message, receipt, result) = if cancelled {
            (
                ReplayExportTracePhase::Cancelled,
                wire::ReplayAnalysisOutcomeKind::ExportCancelled,
                Some("clip export was cancelled"),
                None,
                Ok(()),
            )
        } else if fault == Some(ReplayFault::ExportTimeout) {
            (
                ReplayExportTracePhase::Failed,
                wire::ReplayAnalysisOutcomeKind::ExportFailed,
                Some("clip export timed out"),
                None,
                Err(ReplayExportChildError::new("clip export timed out")),
            )
        } else if fault == Some(ReplayFault::DiskFailure) || output_path.contains("disk-failure") {
            (
                ReplayExportTracePhase::Failed,
                wire::ReplayAnalysisOutcomeKind::ExportFailed,
                Some("disk full"),
                None,
                Ok(()),
            )
        } else {
            let receipt = Self::export_receipt(&request);
            (
                ReplayExportTracePhase::Completed,
                wire::ReplayAnalysisOutcomeKind::Exported,
                None,
                Some(receipt),
                Ok(()),
            )
        };
        self.exports_completed = self.exports_completed.saturating_add(1);
        let packet = protocol::replay_export_result(
            self.generation,
            request_id,
            outcome,
            message,
            receipt.as_ref(),
        )
        .map_err(SessionError::from_protocol)?;
        let publish = self.port.send_control(packet);
        self.flush_port_events(context)?;
        let completion = match publish {
            Ok(()) => ReplayExportCompletion { request_id, result },
            Err(error) => ReplayExportCompletion {
                request_id,
                result: Err(ReplayExportChildError::new(format!(
                    "cannot publish clip export result: {error}"
                ))),
            },
        };
        let delivery = ExportDelivery { completion, phase };
        self.outbound.push(PendingDispatch::ExportCompletion {
            sequence: request_id,
            generation: self.generation,
            delivery,
        });
        if fault == Some(ReplayFault::LateCompletion) {
            let stale_sequence = 900_000 + request_id;
            let stale_delivery = ExportDelivery {
                completion: ReplayExportCompletion {
                    request_id,
                    result: Ok(()),
                },
                phase: ReplayExportTracePhase::Completed,
            };
            self.outbound.push(PendingDispatch::ExportCompletion {
                sequence: stale_sequence,
                generation: self.generation,
                delivery: stale_delivery,
            });
        }
        Ok(())
    }

    fn begin_finalizing(
        &mut self,
        context: &mut ScenarioContext<'_>,
        fatal_error: Option<String>,
    ) -> Result<(), SimulationError> {
        if self.finalizing {
            return Ok(());
        }
        self.finalizing = true;
        self.final_error = fatal_error.or_else(|| self.core.last_error.clone());
        if let Some(wake) = self.client_wake.take() {
            let _ = context.cancel_wake(wake)?;
        }
        if let Some(wake) = self.worker_wake.take() {
            let _ = context.cancel_wake(wake)?;
        }
        if let Some(wake) = self.export_wake.take() {
            let _ = context.cancel_wake(wake)?;
        }
        self.active_export = None;
        let now = now_replay(context);
        if let Err(error) = self.core.finish_loop(&mut self.port, now)
            && self.final_error.is_none()
        {
            self.final_error = Some(error.to_string());
        }
        self.flush_port_events(context)?;
        let active_export = self.core.export.request_id();
        if self.core.export.is_active() {
            let close_result = self.core.close_export(&mut self.port);
            self.flush_port_events(context)?;
            if let Err(error) = close_result
                && self.final_error.is_none()
            {
                self.final_error = Some(error.to_string());
            }
        }
        if let Some(request_id) = active_export {
            self.port.pending_export = None;
            self.port.export_cancelled = false;
            self.port.cancelled_request_id = None;
            self.record_trace(
                context,
                ReplayTraceEvent::Export {
                    request_id,
                    phase: ReplayExportTracePhase::Cancelled,
                },
            )?;
        }
        self.record_lifecycle(context, ReplayLifecycleState::Finalizing)?;
        let elapsed_seconds = context
            .now()
            .nanoseconds()
            .saturating_sub(self.start_time.nanoseconds()) as f64
            / 1_000_000_000.0;
        let finished = match protocol::session_finished(
            self.core.total_events,
            elapsed_seconds,
            self.final_error.as_deref(),
        ) {
            Ok(packet) => Some(packet),
            Err(error) => {
                self.final_error = Some(error.to_string());
                None
            }
        };
        let publish = finished.map(|packet| self.port.send_control(packet));
        self.flush_port_events(context)?;
        if let Some(Err(error)) = publish
            && self.final_error.is_none()
        {
            self.final_error = Some(error.to_string());
        }
        let now = now_replay(context);
        self.port.output.close(now);
        if self.port.output.failed().is_some() {
            self.output_failed_final = true;
            self.complete_finalization(context, true)?;
            return Ok(());
        }
        if self.port.output.is_empty() {
            self.complete_finalization(context, false)?;
            return Ok(());
        }
        let deadline = match self.output_profile {
            OutputProfile::Stalled => {
                let stall_timeout = self.port.output.limits().stall_timeout;
                let initial = self
                    .stall_initial_deadline
                    .unwrap_or_else(|| now.saturating_add(stall_timeout));
                self.port.output.write_deadline(initial)
            }
            _ => now.saturating_add(Duration::from_nanos(self.output_profile.wake_delay_ns())),
        };
        self.schedule_output_wake(context, SimTime::from_nanoseconds(deadline.nanoseconds()))?;
        Ok(())
    }

    fn complete_finalization(
        &mut self,
        context: &mut ScenarioContext<'_>,
        failed_output: bool,
    ) -> Result<(), SimulationError> {
        if self.finalized {
            return Ok(());
        }
        self.output_failed_final |= failed_output;
        let failed = self.port.output.failed().is_some() || self.output_failed_final;
        self.record_trace(
            context,
            ReplayTraceEvent::Output {
                event: ReplayOutputTraceEvent::Closed {
                    control_count: self.port.output.queued_control_count() as u64,
                    control_bytes: self.port.output.queued_control_bytes() as u64,
                    frame_pending: self.port.output.has_frame(),
                    piezo_pending: self.port.output.has_piezo(),
                    lvdt_pending: self.port.output.has_lvdt(),
                    failed,
                },
            },
        )?;
        let outcome = if self.final_error.is_none() && !failed {
            ReplayFinalizationOutcome::Clean
        } else {
            ReplayFinalizationOutcome::Failed
        };
        self.record_trace(
            context,
            ReplayTraceEvent::Finalized {
                total_events: self.core.total_events,
                total_triggers: self.core.total_triggers,
                outcome,
            },
        )?;
        self.record_lifecycle(context, ReplayLifecycleState::Finalized)?;
        if let Some(wake) = self.output_wake.take() {
            let _ = context.cancel_wake(wake)?;
        }
        self.finalized = true;
        Ok(())
    }

    fn apply_fault(&mut self, fault: ReplayFault) {
        match fault {
            ReplayFault::MalformedFrame => {
                self.packet_fault_override = Some(ReplayDecodeFaultKind::Malformed);
            }
            ReplayFault::TruncatedFrame => {
                self.packet_fault_override = Some(ReplayDecodeFaultKind::Truncated);
            }
            ReplayFault::OversizedFrame => {
                self.packet_fault_override = Some(ReplayDecodeFaultKind::Oversized);
            }
            ReplayFault::UnknownEnum => {
                self.packet_fault_override = Some(ReplayDecodeFaultKind::UnknownEnum);
            }
            ReplayFault::StaleGeneration => {
                self.generation_delta = 1;
            }
            ReplayFault::DuplicateCommand => {
                self.force_duplicate_next = true;
            }
            ReplayFault::SourceMutation => {
                self.port.source_read_error = Some("replay source changed".to_owned());
            }
            ReplayFault::SourceCorruption => {
                self.port.source_read_error = Some("MCAP chunk decode failed".to_owned());
            }
            ReplayFault::IndexFailure => {
                self.port.index_failure = Some("replay source changed during indexing".to_owned());
            }
            ReplayFault::RelocateFailure => {
                self.port.relocation_override = Some(true);
            }
            ReplayFault::DiskFailure | ReplayFault::ExportTimeout | ReplayFault::LateCompletion => {
                self.pending_export_fault = Some(fault);
            }
            ReplayFault::OutputQueueFull => {
                self.port.force_queue_full_once = true;
            }
            ReplayFault::OutputStall | ReplayFault::OutputDrainTimeout => {
                self.writer_failure_override = Some(OutputProfile::Stalled);
            }
            ReplayFault::OutputEpipe => {
                self.writer_failure_override = Some(OutputProfile::BrokenPipe);
            }
            ReplayFault::PreviewError => {
                self.port.preview_update_failure = true;
            }
        }
    }

    fn encode_single_action(
        &mut self,
        action: ScriptAction,
    ) -> Result<Vec<ClientPacketMeta>, String> {
        let (bytes, decode_fault, command) = match action {
            ScriptAction::Command(kind) => (protocol::encode_command(kind)?, None, None),
            ScriptAction::Display {
                request_id,
                target_fps,
                accumulation_ms,
            } => (
                protocol::encode_display_request(
                    self.generation,
                    request_id,
                    VisualizationSettings {
                        target_fps,
                        accumulation_ms,
                        ..VisualizationSettings::default()
                    },
                )?,
                None,
                None,
            ),
            ScriptAction::Replay {
                request_id,
                generation_delta,
                operation,
            } => {
                let operation_trace = operation_trace_of(&operation);
                self.command_operations.insert(request_id, operation_trace);
                let pending_delta = std::mem::take(&mut self.generation_delta);
                let input_path = self.core.source_path.to_string_lossy().into_owned();
                let command = ReplayCommand {
                    generation: self.generation + generation_delta + pending_delta,
                    request_id,
                    source_generation: self.generation,
                    input_path: Some(input_path),
                    operation,
                };
                (
                    protocol::encode_replay_command(&command)?,
                    None,
                    Some((request_id, operation_trace)),
                )
            }
            ScriptAction::ReplayRelocate {
                request_id,
                input_path,
            } => {
                let operation_trace = ReplayOperationTrace::RelocateSource;
                self.command_operations.insert(request_id, operation_trace);
                let command = ReplayCommand {
                    generation: self.generation,
                    request_id,
                    source_generation: self.generation,
                    input_path: Some(input_path),
                    operation: ReplayOperation::RelocateSource,
                };
                (
                    protocol::encode_replay_command(&command)?,
                    None,
                    Some((request_id, operation_trace)),
                )
            }
            ScriptAction::ExportCancel { request_id } => (
                protocol::encode_export_cancel(self.generation, request_id)?,
                None,
                None,
            ),
            ScriptAction::Malformed { kind } => (malformed_packet(kind)?, Some(kind), None),
            ScriptAction::Repeated(inner) => {
                let mut packets = self.encode_single_action(*inner)?;
                if let Some(first) = packets.first().cloned() {
                    packets.push(first);
                }
                return Ok(packets);
            }
        };
        Ok(vec![ClientPacketMeta {
            bytes,
            decode_fault,
            command,
        }])
    }

    fn encode_script_action(
        &mut self,
        action: ScriptAction,
    ) -> Result<Vec<ClientPacketMeta>, String> {
        if let Some(kind) = self.packet_fault_override.take() {
            return Ok(vec![ClientPacketMeta {
                bytes: malformed_packet(kind)?,
                decode_fault: Some(kind),
                command: None,
            }]);
        }
        let mut packets = self.encode_single_action(action)?;
        if self.force_duplicate_next {
            self.force_duplicate_next = false;
            if let Some(first) = packets.first().cloned() {
                packets.push(first);
            }
        }
        Ok(packets)
    }
}

struct SessionSummary {
    generation: u64,
    total_events: u64,
    total_triggers: u64,
    outcome: ReplayFinalizationOutcome,
    frames_emitted: u64,
    diagnostics_published: u64,
    dropped_frames: u64,
    exports_started: u64,
    exports_completed: u64,
    decode_rejections: u64,
    faults_applied: u64,
    final_error: bool,
}

pub struct ReplaySimulation {
    seed: SimSeed,
    script_rng: DetRng,
    session: Option<ReplaySession>,
    session_index: u8,
    done: bool,
    pending_messages: BTreeSet<MessageId>,
    client_packets: BTreeMap<(u64, u64), ClientPacketMeta>,
    export_completions: BTreeMap<(u64, u64), ExportDelivery>,
    output_failures: BTreeMap<(u64, u64), String>,
    next_client_sequence: u64,
    completed: Vec<SessionSummary>,
    total_decode_rejections: u64,
    total_faults_applied: u64,
}

impl ReplaySimulation {
    pub fn new(seed: SimSeed) -> Self {
        let script_rng = RngStream::new(seed, RngDomain::Replay, CLIENT, 0).generator();
        Self {
            seed,
            script_rng,
            session: None,
            session_index: 0,
            done: false,
            pending_messages: BTreeSet::new(),
            client_packets: BTreeMap::new(),
            export_completions: BTreeMap::new(),
            output_failures: BTreeMap::new(),
            next_client_sequence: 1,
            completed: Vec::new(),
            total_decode_rejections: 0,
            total_faults_applied: 0,
        }
    }

    fn send_kernel_message(
        &mut self,
        context: &mut ScenarioContext<'_>,
        from: ActorId,
        to: ActorId,
        sequence: u64,
        generation: u64,
        payload_bytes: u64,
    ) -> Result<MessageId, SimulationError> {
        let message_id = context.send_message(from, to, sequence, generation, payload_bytes)?;
        self.pending_messages.insert(message_id);
        Ok(message_id)
    }

    fn flush_outbound(&mut self, context: &mut ScenarioContext<'_>) -> Result<(), SimulationError> {
        let dispatches = match self.session.as_mut() {
            Some(session) => std::mem::take(&mut session.outbound),
            None => Vec::new(),
        };
        for dispatch in dispatches {
            match dispatch {
                PendingDispatch::OutputFailure {
                    sequence,
                    generation,
                    message,
                } => {
                    self.output_failures.insert((sequence, generation), message);
                    self.send_kernel_message(context, OUTPUT, WORKER, sequence, generation, 0)?;
                }
                PendingDispatch::ExportCompletion {
                    sequence,
                    generation,
                    delivery,
                } => {
                    self.export_completions
                        .insert((sequence, generation), delivery);
                    self.send_kernel_message(context, EXPORT, WORKER, sequence, generation, 0)?;
                }
            }
        }
        Ok(())
    }

    fn start_session(&mut self, context: &mut ScenarioContext<'_>) -> Result<(), SimulationError> {
        let index = self.session_index;
        let now = context.now();
        let (generation, source, profile, loop_flag, script, initial_fault) = if index == 0 {
            (
                SESSION_A_GENERATION,
                source_a(),
                OutputProfile::Normal,
                false,
                session_a_script(),
                None,
            )
        } else {
            let fault_spec = context.replay_fault(SESSION_B_FAULT_ORDINAL)?;
            let initial_fault = match fault_spec {
                Some(FaultSpec::Replay { fault, .. }) => Some(fault),
                _ => None,
            };
            let profile = match initial_fault {
                Some(ReplayFault::OutputStall | ReplayFault::OutputDrainTimeout) => {
                    OutputProfile::Stalled
                }
                Some(ReplayFault::OutputEpipe) => OutputProfile::BrokenPipe,
                Some(ReplayFault::OutputQueueFull) => OutputProfile::QueueFull,
                _ => match self.seed.value() % 4 {
                    0 => OutputProfile::SlowConsumer,
                    1 => OutputProfile::Stalled,
                    2 => OutputProfile::BrokenPipe,
                    _ => OutputProfile::QueueFull,
                },
            };
            (
                SESSION_B_GENERATION,
                source_b(),
                profile,
                false,
                session_b_script(),
                initial_fault,
            )
        };
        if initial_fault.is_some() {
            self.total_faults_applied = self.total_faults_applied.saturating_add(1);
        }
        let mut session = match ReplaySession::new(ReplaySessionSpec {
            generation,
            source,
            output_profile: profile,
            accumulation_ms: 50,
            playback_loop: loop_flag,
            script,
            start_time: now,
            initial_fault,
        }) {
            Ok(session) => session,
            Err(error) => {
                self.done = true;
                return self.record_session_failure_summary(generation, error);
            }
        };
        session.record_lifecycle(context, ReplayLifecycleState::Created)?;
        let limits = session.port.output.limits();
        let frame_interval_ns = u64::try_from(session.core.frame_interval.as_nanos()).unwrap_or(0);
        session.record_trace(
            context,
            ReplayTraceEvent::Limits {
                control_count_limit: limits.control_count_limit as u64,
                control_byte_limit: limits.control_byte_limit as u64,
                frame_interval_ns,
            },
        )?;
        if let Some(fault) = initial_fault {
            session.apply_fault(fault);
            session.faults_applied = session.faults_applied.saturating_add(1);
            session.record_trace(context, ReplayTraceEvent::FaultApplied { kind: fault })?;
        }
        let now_replay_time = now_replay(context);
        let initial = session
            .core
            .send_initial_messages(&mut session.port, now_replay_time, None);
        session.flush_port_events(context)?;
        let initial_error = initial.err().map(|error| error.to_string());
        if initial_error.is_none() {
            session.record_lifecycle(context, ReplayLifecycleState::Ready)?;
            let lifecycle = if session.core.timeline.playback.is_playing() {
                ReplayLifecycleState::Playing
            } else {
                ReplayLifecycleState::Paused
            };
            session.record_lifecycle(context, lifecycle)?;
        }
        let first_delay = session
            .script
            .front()
            .map(|step| step.delay_ns)
            .unwrap_or(1_000_000);
        self.session = Some(session);
        self.flush_outbound(context)?;
        if let Some(error) = initial_error {
            self.finalize_current(context, Some(error))?;
            return Ok(());
        }
        let jitter = self.script_rng.below(100_000);
        let delay = SimDuration::from_nanoseconds(first_delay.saturating_add(jitter));
        let wake_at = context.wake_at_after(delay)?;
        let wake_id = context.schedule_wake(CLIENT, wake_at, WakeReason::ReplayClientStep)?;
        if let Some(session) = self.session.as_mut() {
            session.client_wake = Some(wake_id);
        }
        let pump_result = match self.session.as_mut() {
            Some(session) => session.pump_worker(context),
            None => Ok(()),
        };
        self.apply_pump_result(context, pump_result)?;
        Ok(())
    }

    fn record_session_failure_summary(
        &mut self,
        generation: u64,
        error: String,
    ) -> Result<(), SimulationError> {
        self.completed.push(SessionSummary {
            generation,
            total_events: 0,
            total_triggers: 0,
            outcome: ReplayFinalizationOutcome::Failed,
            frames_emitted: 0,
            diagnostics_published: 0,
            dropped_frames: 0,
            exports_started: 0,
            exports_completed: 0,
            decode_rejections: 0,
            faults_applied: 0,
            final_error: !error.is_empty(),
        });
        Ok(())
    }

    fn apply_pump_result(
        &mut self,
        context: &mut ScenarioContext<'_>,
        result: Result<(), SessionError>,
    ) -> Result<(), SimulationError> {
        match result {
            Ok(()) => {
                self.flush_outbound(context)?;
                let stopped = self.session.as_ref().is_some_and(|session| session.stopped);
                if stopped {
                    self.finalize_current(context, None)?;
                }
                Ok(())
            }
            Err(SessionError::Simulation(error)) => Err(error),
            Err(SessionError::Fatal(error)) => self.finalize_current(context, Some(error)),
        }
    }

    fn finalize_current(
        &mut self,
        context: &mut ScenarioContext<'_>,
        fatal_error: Option<String>,
    ) -> Result<(), SimulationError> {
        let result = match self.session.as_mut() {
            Some(session) => session.begin_finalizing(context, fatal_error),
            None => return Ok(()),
        };
        result?;
        self.flush_outbound(context)?;
        self.complete_session_if_ready(context)
    }

    fn complete_session_if_ready(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        if !self
            .session
            .as_ref()
            .is_some_and(|session| session.finalized)
        {
            return Ok(());
        }
        let Some(session) = self.session.take() else {
            return Ok(());
        };
        let outcome = if session.final_error.is_none() && !session.output_failed_final {
            ReplayFinalizationOutcome::Clean
        } else {
            ReplayFinalizationOutcome::Failed
        };
        self.completed.push(SessionSummary {
            generation: session.generation,
            total_events: session.core.total_events,
            total_triggers: session.core.total_triggers,
            outcome,
            frames_emitted: session.frames_emitted,
            diagnostics_published: session.diagnostics_published,
            dropped_frames: session.port.output.dropped_frames(),
            exports_started: session.exports_started,
            exports_completed: session.exports_completed,
            decode_rejections: session.decode_rejections,
            faults_applied: session.faults_applied,
            final_error: session.final_error.is_some(),
        });
        self.client_packets.clear();
        self.export_completions.clear();
        self.output_failures.clear();
        if self.session_index == 0 {
            self.session_index = 1;
            self.start_session(context)?;
        } else {
            self.done = true;
        }
        Ok(())
    }

    fn execute_client_step(
        &mut self,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        let Some(step) = self
            .session
            .as_mut()
            .and_then(|session| session.script.pop_front())
        else {
            return Ok(());
        };
        let fault_spec = context.replay_fault(step.ordinal)?;
        let (generation, encoding_result, next_delay, fatal_error) = {
            let Some(session) = self.session.as_mut() else {
                return Ok(());
            };
            if let Some(FaultSpec::Replay { fault, .. }) = fault_spec {
                session.apply_fault(fault);
                session.faults_applied = session.faults_applied.saturating_add(1);
                session.record_trace(context, ReplayTraceEvent::FaultApplied { kind: fault })?;
            }
            let encoding_result = session.encode_script_action(step.action);
            let next_delay = session.script.front().map(|next| next.delay_ns);
            let fatal_error = encoding_result.as_ref().err().cloned();
            (session.generation, encoding_result, next_delay, fatal_error)
        };
        if let Some(FaultSpec::Replay { .. }) = fault_spec {
            self.total_faults_applied = self.total_faults_applied.saturating_add(1);
        }
        if let Some(error) = fatal_error {
            return self.finalize_current(context, Some(error));
        }
        let packets = match encoding_result {
            Ok(packets) => packets,
            Err(error) => return self.finalize_current(context, Some(error)),
        };
        if let Some(delay_ns) = next_delay {
            let jitter = self.script_rng.below(100_000);
            let delay = SimDuration::from_nanoseconds(delay_ns.saturating_add(jitter));
            let wake_at = context.wake_at_after(delay)?;
            let wake_id = context.schedule_wake(CLIENT, wake_at, WakeReason::ReplayClientStep)?;
            if let Some(session) = self.session.as_mut() {
                if let Some(previous) = session.client_wake.take() {
                    let _ = context.cancel_wake(previous)?;
                }
                session.client_wake = Some(wake_id);
            }
        }
        for packet in packets {
            let sequence = self.next_client_sequence;
            self.next_client_sequence = self.next_client_sequence.saturating_add(1);
            let payload_bytes = packet.bytes.len() as u64;
            let command = packet.command;
            self.client_packets.insert((sequence, generation), packet);
            if let Some((request_id, operation)) = command
                && let Some(session) = self.session.as_ref()
            {
                session.record_trace(
                    context,
                    ReplayTraceEvent::CommandSent {
                        sequence: request_id,
                        operation,
                    },
                )?;
            }
            self.send_kernel_message(context, CLIENT, WORKER, sequence, generation, payload_bytes)?;
        }
        Ok(())
    }

    fn deliver_client_packet(
        &mut self,
        context: &mut ScenarioContext<'_>,
        sequence: u64,
        generation: u64,
    ) -> Result<(), SimulationError> {
        let Some(packet) = self.client_packets.get(&(sequence, generation)) else {
            return Ok(());
        };
        let decode_fault = packet.decode_fault;
        let decoded = protocol::decode_control(&packet.bytes);
        match decoded {
            Ok(message) => {
                let event = ReplayControlEvent::Message(message);
                let pump = {
                    if let Some(session) = self.session.as_mut() {
                        session.pending_controls.push_back(event);
                        session.pump_worker(context)
                    } else {
                        Ok(())
                    }
                };
                self.apply_pump_result(context, pump)?;
            }
            Err(error) => {
                let kind = decode_fault.unwrap_or(ReplayDecodeFaultKind::Malformed);
                let fatal = error.fatal;
                let category = error.category;
                let message = error.message;
                let mut simulation_error = None;
                let pump = {
                    if let Some(session) = self.session.as_mut() {
                        session.decode_rejections = session.decode_rejections.saturating_add(1);
                        match session
                            .record_trace(context, ReplayTraceEvent::DecodeRejected { kind, fatal })
                        {
                            Ok(()) => {}
                            Err(error) => simulation_error = Some(error),
                        }
                        session
                            .pending_controls
                            .push_back(ReplayControlEvent::DecodeError {
                                category,
                                message,
                                fatal,
                            });
                        session.pump_worker(context)
                    } else {
                        Ok(())
                    }
                };
                if let Some(error) = simulation_error {
                    return Err(error);
                }
                self.total_decode_rejections = self.total_decode_rejections.saturating_add(1);
                self.apply_pump_result(context, pump)?;
            }
        }
        Ok(())
    }

    fn deliver_export_completion(
        &mut self,
        context: &mut ScenarioContext<'_>,
        sequence: u64,
        generation: u64,
    ) -> Result<(), SimulationError> {
        let Some(delivery) = self.export_completions.remove(&(sequence, generation)) else {
            return Ok(());
        };
        let request_id = delivery.completion.request_id;
        let active_matches = match self.session.as_ref() {
            Some(session) => matches!(
                session.core.export,
                ReplayExportLifecycle::Active {
                    request_id: active_request,
                    ..
                } if active_request == request_id
            ),
            None => false,
        };
        let result = {
            let Some(session) = self.session.as_mut() else {
                return Ok(());
            };
            if active_matches {
                if session
                    .port
                    .pending_export
                    .as_ref()
                    .is_some_and(|request| request.request_id == request_id)
                {
                    session.port.pending_export = None;
                }
                session.record_trace(
                    context,
                    ReplayTraceEvent::Export {
                        request_id,
                        phase: delivery.phase,
                    },
                )?;
            } else {
                session.record_trace(
                    context,
                    ReplayTraceEvent::Export {
                        request_id,
                        phase: ReplayExportTracePhase::LateCompletionIgnored,
                    },
                )?;
            }
            session.step(context, |core, _port| {
                core.handle_export_completion(delivery.completion)
            })
        };
        self.apply_pump_result(context, result.map(|_| ()))?;
        Ok(())
    }

    fn deliver_output_failure(
        &mut self,
        context: &mut ScenarioContext<'_>,
        sequence: u64,
        generation: u64,
    ) -> Result<(), SimulationError> {
        let Some(message) = self.output_failures.remove(&(sequence, generation)) else {
            return Ok(());
        };
        let pump = {
            if let Some(session) = self.session.as_mut() {
                session
                    .pending_controls
                    .push_back(ReplayControlEvent::OutputFailed(message));
                session.pump_worker(context)
            } else {
                Ok(())
            }
        };
        self.apply_pump_result(context, pump)?;
        Ok(())
    }

    fn handle_wake(
        &mut self,
        context: &mut ScenarioContext<'_>,
        wake_id: WakeId,
        actor: ActorId,
    ) -> Result<(), SimulationError> {
        match actor {
            CLIENT => {
                if let Some(session) = self.session.as_mut()
                    && session.client_wake == Some(wake_id)
                {
                    session.client_wake = None;
                }
                self.execute_client_step(context)?;
            }
            WORKER => {
                if let Some(session) = self.session.as_mut()
                    && session.worker_wake == Some(wake_id)
                {
                    session.worker_wake = None;
                }
                let result = match self.session.as_mut() {
                    Some(session) => session.pump_worker(context),
                    None => Ok(()),
                };
                self.apply_pump_result(context, result)?;
            }
            OUTPUT => {
                let result = match self.session.as_mut() {
                    Some(session) => session.handle_output_wake(context, wake_id),
                    None => Ok(()),
                };
                match result {
                    Ok(()) => {
                        self.flush_outbound(context)?;
                        self.complete_session_if_ready(context)?;
                    }
                    Err(SessionError::Simulation(error)) => return Err(error),
                    Err(SessionError::Fatal(error)) => {
                        self.finalize_current(context, Some(error))?;
                    }
                }
            }
            EXPORT => {
                let result = match self.session.as_mut() {
                    Some(session) => session.handle_export_wake(context, wake_id),
                    None => Ok(()),
                };
                match result {
                    Ok(()) => {
                        self.flush_outbound(context)?;
                    }
                    Err(SessionError::Simulation(error)) => return Err(error),
                    Err(SessionError::Fatal(error)) => {
                        self.finalize_current(context, Some(error))?;
                    }
                }
            }
            other => {
                return Err(SimulationError::UnexpectedWake {
                    actor: other,
                    reason: WakeReason::ReplayWorkerDeadline,
                });
            }
        }
        Ok(())
    }

    fn handle_message(
        &mut self,
        context: &mut ScenarioContext<'_>,
        message_id: MessageId,
        from: ActorId,
        to: ActorId,
        sequence: u64,
        generation: u64,
    ) -> Result<(), SimulationError> {
        self.pending_messages.remove(&message_id);
        if to != WORKER
            || self.session.is_none()
            || self
                .session
                .as_ref()
                .is_some_and(|session| session.finalizing || session.finalized)
        {
            return Ok(());
        }
        match from {
            CLIENT => self.deliver_client_packet(context, sequence, generation)?,
            EXPORT => self.deliver_export_completion(context, sequence, generation)?,
            OUTPUT => self.deliver_output_failure(context, sequence, generation)?,
            _ => {}
        }
        Ok(())
    }
}

impl Simulation for ReplaySimulation {
    fn start(&mut self, context: &mut ScenarioContext<'_>) -> Result<(), SimulationError> {
        self.start_session(context)
    }

    fn handle(
        &mut self,
        event: SimulationEvent,
        context: &mut ScenarioContext<'_>,
    ) -> Result<(), SimulationError> {
        match event {
            SimulationEvent::Wake { wake_id, actor, .. } => {
                self.handle_wake(context, wake_id, actor)
            }
            SimulationEvent::Message {
                message_id,
                from,
                to,
                sequence,
                generation,
                ..
            } => self.handle_message(context, message_id, from, to, sequence, generation),
        }
    }

    fn is_complete(&self) -> bool {
        self.done && self.session.is_none() && self.pending_messages.is_empty()
    }

    fn canonical_output(&self) -> Result<Vec<u8>, SimulationError> {
        let mut output = String::new();
        output.push_str("capture-sim-output 1\n");
        output.push_str("scenario=replay_worker\n");
        output.push_str(&format!("sessions={}\n", self.completed.len()));
        output.push_str(&format!("faults_applied={}\n", self.total_faults_applied));
        output.push_str(&format!(
            "decode_rejections={}\n",
            self.total_decode_rejections
        ));
        for session in &self.completed {
            output.push_str(&format!(
                "session generation={} outcome={} events={} triggers={} frames={} diagnostics={} dropped_frames={} exports_started={} exports_completed={} decode_rejections={} faults={} final_error={}\n",
                session.generation,
                session.outcome.name(),
                session.total_events,
                session.total_triggers,
                session.frames_emitted,
                session.diagnostics_published,
                session.dropped_frames,
                session.exports_started,
                session.exports_completed,
                session.decode_rejections,
                session.faults_applied,
                session.final_error
            ));
        }
        let bytes = output.into_bytes();
        if bytes.len() > MAX_RUN_OUTPUT_BYTES {
            return Err(SimulationError::OutputTooLarge {
                bytes: bytes.len(),
                limit: MAX_RUN_OUTPUT_BYTES,
            });
        }
        Ok(bytes)
    }
}
