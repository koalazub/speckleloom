use std::{path::PathBuf, time::Duration};

use capture_protocol_core::{ReplayLvdtBatch, ReplayLvdtStatus};
use event_filters::SensorTimeRange;
use native_stream_types::{
    LvdtChannel, LvdtReplaySample, NativeEvent, NativeTrigger, PiezoSample,
};

use crate::{LvdtReplayTimeline, ReplayStepTargets};
use crate::replay_protocol::wire;
use crate::replay_protocol::{
    self as protocol, CommandKind, ConfigurationOutcome, ConfigurationStatePacket, ControlMessage,
    DeviceInfo, DiagnosticCategory, DisplayConfigurationRequest, INITIAL_CONFIGURATION_REQUEST_ID,
    MAX_PLAYBACK_RATE, MIN_PLAYBACK_RATE, PlaybackSelection, ReplayCommand, ReplayDiagnostics,
    ReplayOperation, ReplaySnapshot, VisualizationSettings,
};

use super::export::{
    ReplayClipMode, ReplayExportChildError, ReplayExportCompletion, ReplayExportLifecycle,
    ReplayExportRequest,
};
use super::filters::{FilterChange, FilterState, ReplayFilterError};
use super::preview::{PreviewRuntime, ReplayFrame, ReplayPreviewStats};
use super::rate_window::{EventRateWindow, representative_window_report};
use super::time::{ReplayTime, frame_interval};
use super::timeline::{
    FrameDisposition, ImmediateFrame, Playback, PositionReset, SourceState, TimelineState,
};
use super::wait::{
    ReplayWaitKind, ReplayWaitPlan, frame_due, preview_frame_pending, replay_wait_plan,
};
use super::{DiagnosticsPriority, DiagnosticsScheduler, WakeCounters};

const MAX_REPLAY_ACCUMULATION_MS: u32 = 10_000;
const MAX_PIEZO_BATCH_SAMPLES: usize = 1024;
const MAX_REPLAY_LVDT_BATCH_SAMPLES: usize = 8_192;
const MAX_REPLAY_LVDT_RESET_SAMPLES: usize = 32_768;
const REPLAY_LVDT_RESET_LOOKBACK_US: u64 = 4_000_000;

#[derive(Debug)]
pub struct ReplayBatch {
    pub events: Vec<NativeEvent>,
    pub triggers: Vec<NativeTrigger>,
    pub sensor_clock_us: u64,
}

impl ReplayBatch {
    pub fn empty() -> Self {
        Self {
            events: Vec::new(),
            triggers: Vec::new(),
            sensor_clock_us: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayIndexPoll {
    pub failure: Option<String>,
    pub activity_changed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayRelocationProbe {
    pub token: u64,
    pub width: u32,
    pub height: u32,
    pub start_us: u64,
    pub end_us: u64,
    pub source_path: PathBuf,
    pub source_label: String,
}

#[derive(Debug)]
pub struct ReplayPortCause(Box<dyn std::error::Error + Send + Sync + 'static>);

impl ReplayPortCause {
    pub fn new(error: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self(Box::new(error))
    }

    pub fn message(message: impl Into<String>) -> Self {
        Self(Box::new(ReplayPortMessage {
            message: message.into(),
        }))
    }
}

impl std::fmt::Display for ReplayPortCause {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}

impl std::error::Error for ReplayPortCause {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
struct ReplayPortMessage {
    message: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ReplayPortError {
    #[error("replay source batch read failed: {0}")]
    ReadBatch(#[source] ReplayPortCause),
    #[error("replay index failed: {0}")]
    Index(#[source] ReplayPortCause),
    #[error("replay seek failed: {0}")]
    Seek(#[source] ReplayPortCause),
    #[error("replay relocation probe failed: {0}")]
    ProbeRelocation(#[source] ReplayPortCause),
    #[error("replay relocation seek failed: {0}")]
    SeekRelocation(#[source] ReplayPortCause),
    #[error("replay relocation commit failed: {0}")]
    CommitRelocation(#[source] ReplayPortCause),
    #[error("preview update failed: {0}")]
    PreviewUpdate(#[source] ReplayPortCause),
    #[error("preview frame failed: {0}")]
    PreviewFrame(#[source] ReplayPortCause),
    #[error("preview reset validation failed: {0}")]
    ValidatePreviewReset(#[source] ReplayPortCause),
    #[error("preview reset failed: {0}")]
    ResetPreview(#[source] ReplayPortCause),
    #[error("preview settings failed: {0}")]
    PreviewSettings(#[source] ReplayPortCause),
    #[error("export start failed: {0}")]
    ExportStart(#[source] ReplayPortCause),
    #[error("export join failed: {0}")]
    ExportJoin(#[source] ReplayPortCause),
    #[error("export poll failed: {0}")]
    ExportPoll(#[source] ReplayPortCause),
    #[error("control output failed: {0}")]
    SendControl(#[source] ReplayPortCause),
    #[error("frame output failed: {0}")]
    SendFrame(#[source] ReplayPortCause),
    #[error("piezo output failed: {0}")]
    SendPiezo(#[source] ReplayPortCause),
    #[error("lvdt output failed: {0}")]
    SendLvdt(#[source] ReplayPortCause),
}

pub trait ReplayPort {
    fn canonicalize_path(&mut self, path: &str) -> PathBuf;
    fn read_batch(&mut self, batch: &mut ReplayBatch) -> Result<bool, ReplayPortError>;
    fn poll_index(&mut self) -> ReplayIndexPoll;
    fn index_now(&mut self) -> Result<(), ReplayPortError>;
    fn seek(&mut self, target_us: u64) -> Result<(), ReplayPortError>;
    fn step_targets(&self, cursor_us: u64) -> ReplayStepTargets;
    fn activity(&self) -> (&[u32], &[u32]);
    fn probe_relocation(
        &mut self,
        requested_path: &str,
    ) -> Result<ReplayRelocationProbe, ReplayPortError>;
    fn seek_relocation(&mut self, token: u64, cursor_us: u64) -> Result<(), ReplayPortError>;
    fn commit_relocation(&mut self, token: u64) -> Result<(), ReplayPortError>;
    fn abort_relocation(&mut self, token: u64);
    fn preview_update(&mut self, batch: &mut ReplayBatch) -> Result<(), ReplayPortError>;
    fn preview_frame(&mut self) -> Result<ReplayFrame, ReplayPortError>;
    fn preview_stats(&self) -> ReplayPreviewStats;
    fn validate_preview_reset(&self) -> Result<(), ReplayPortError>;
    fn reset_preview(&mut self) -> Result<(), ReplayPortError>;
    fn set_preview_accumulation_ms(&mut self, accumulation_ms: u32) -> Result<(), ReplayPortError>;
    fn preview_retained_bytes(&self) -> usize;
    fn start_export(&mut self, request: ReplayExportRequest) -> Result<(), ReplayPortError>;
    fn cancel_export(&mut self);
    fn join_export(&mut self) -> Result<(), ReplayPortError>;
    fn poll_export(&mut self) -> Result<Option<ReplayExportCompletion>, ReplayPortError>;
    fn send_control(&mut self, packet: Vec<u8>) -> Result<(), ReplayPortError>;
    fn send_frame(&mut self, packet: Vec<u8>) -> Result<(), ReplayPortError>;
    fn send_piezo(&mut self, packet: Vec<u8>) -> Result<(), ReplayPortError>;
    fn send_lvdt(&mut self, packet: Vec<u8>) -> Result<(), ReplayPortError>;
    fn discard_frame(&mut self);
    fn output_failure(&self) -> Option<String>;
    fn output_dropped_frames(&self) -> u64;
}

#[derive(Clone, Debug, PartialEq)]
pub enum ReplayControlEvent {
    Eof,
    OutputFailed(String),
    ExportFinished(u64),
    DecodeError {
        category: DiagnosticCategory,
        message: String,
        fatal: bool,
    },
    Message(ControlMessage),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayControlAction {
    Continue,
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayBatchStep {
    Skipped,
    Staged,
    Exhausted,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayPacingDecision {
    Ready,
    FrameDue,
    Interrupted,
    Wait {
        deadline: ReplayTime,
        kind: ReplayWaitKind,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum ReplayCommandError {
    #[error("invalid replay range: {0}")]
    InvalidRange(#[source] event_filters::PlaybackSelectionError),
}

#[derive(Debug, thiserror::Error)]
pub enum ReplayError {
    #[error("replay initialization failed: {0}")]
    Initial(#[source] ReplayFilterError),
    #[error("replay seek to playback start failed: {0}")]
    InitialSeek(#[source] ReplayPortError),
    #[error("replay filter failed: {0}")]
    Filter(#[source] ReplayFilterError),
    #[error("preview update failed: {0}")]
    PreviewUpdate(#[source] ReplayPortError),
    #[error("preview frame failed: {0}")]
    PreviewFrame(#[source] ReplayPortError),
    #[error("replay preview settings failed: {0}")]
    PreviewSettings(#[source] ReplayPortError),
    #[error("replay preview reset failed: {0}")]
    PreviewReset(#[source] ReplayPortError),
    #[error("replay loop seek failed: {0}")]
    LoopSeek(#[source] ReplayPortError),
    #[error("cannot start clip export: {0}")]
    ExportStart(#[source] ReplayPortError),
    #[error("clip export failed: {0}")]
    ExportChild(#[source] ReplayExportChildError),
    #[error("cannot poll clip export: {0}")]
    ExportPoll(#[source] ReplayPortError),
    #[error("cannot close clip export: {0}")]
    ExportClose(#[source] ReplayPortError),
    #[error("protocol output failed: {0}")]
    Output(#[source] ReplayPortError),
    #[error("replay protocol failed: {0}")]
    Protocol(#[source] protocol::ReplayProtocolError),
    #[error("{0}")]
    Command(#[source] ReplayCommandError),
    #[error("replay source read failed: {0}")]
    ReadBatch(#[source] ReplayPortError),
}

pub struct ReplayCoreInit {
    pub generation: u64,
    pub source_path: PathBuf,
    pub source_label: String,
    pub width: u32,
    pub height: u32,
    pub start_us: u64,
    pub end_us: u64,
    pub playback_start_us: u64,
    pub playback_end_us: u64,
    pub selection: PlaybackSelection,
    pub playback_loop: bool,
    pub visualization: VisualizationSettings,
    pub preview_fps: f64,
    pub accumulation_ms: u32,
    pub piezo_samples: Vec<PiezoSample>,
    pub lvdt_timeline: LvdtReplayTimeline,
    pub now: ReplayTime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StagedBatch {
    endpoint_us: u64,
    navigation_generation: u64,
}

#[derive(Debug)]
struct PiezoState {
    samples: Vec<PiezoSample>,
    index: usize,
    first_sensor_us: Option<u64>,
    last_frame_us: Option<u64>,
}

#[derive(Debug)]
struct LvdtState {
    channel: Option<LvdtChannel>,
    samples: Vec<LvdtReplaySample>,
    source_sample_count: u64,
    sequence: u64,
    emitted: bool,
    navigation_generation: Option<u64>,
    last_cursor_us: Option<u64>,
    next_index: usize,
}

pub struct ReplayCore {
    pub generation: u64,
    pub source_path: PathBuf,
    pub source_label: String,
    pub width: u32,
    pub height: u32,
    pub start_us: u64,
    pub end_us: u64,
    pub activity_on: Vec<u32>,
    pub activity_off: Vec<u32>,
    pub timeline: TimelineState,
    pub preview_runtime: PreviewRuntime,
    pub immediate: ImmediateFrame,
    pub next_frame_at: ReplayTime,
    pub frame_interval: Duration,
    pub target_fps: f64,
    pub accumulation_ms: u32,
    pub skipped_batches: u64,
    pub processing_ms: f64,
    pub visualization: VisualizationSettings,
    pub last_configuration_request_id: u64,
    pub total_events: u64,
    pub positive_events: u64,
    pub negative_events: u64,
    pub total_triggers: u64,
    pub diagnostic_sequence: u64,
    pub batch: ReplayBatch,
    pub filters: FilterState,
    pub export: ReplayExportLifecycle,
    pub last_error: Option<String>,
    pub wake_counters: WakeCounters,
    pub diagnostics: DiagnosticsScheduler,
    rate_window: EventRateWindow,
    staged_batch: Option<StagedBatch>,
    piezo: PiezoState,
    lvdt: LvdtState,
}

impl ReplayCore {
    pub fn new(init: ReplayCoreInit) -> Result<Self, ReplayError> {
        let filters = FilterState::new(init.width, init.height).map_err(ReplayError::Initial)?;
        let LvdtReplayTimeline {
            channel: lvdt_channel,
            samples: lvdt_samples,
            source_sample_count: lvdt_source_sample_count,
            ..
        } = init.lvdt_timeline;
        Ok(Self {
            generation: init.generation,
            source_path: init.source_path,
            source_label: init.source_label,
            width: init.width,
            height: init.height,
            start_us: init.start_us,
            end_us: init.end_us,
            activity_on: Vec::new(),
            activity_off: Vec::new(),
            timeline: TimelineState {
                playback_start_us: init.playback_start_us,
                playback_end_us: init.playback_end_us,
                playback_loop: init.playback_loop,
                cursor_us: init.playback_start_us,
                delivered_endpoint_us: None,
                playback: Playback::Playing,
                rate: 1.0,
                pacing_anchor_us: init.playback_start_us,
                pacing_anchor_at: init.now,
                source: SourceState::Active,
                navigation_generation: 0,
                selection: init.selection,
            },
            preview_runtime: PreviewRuntime::default(),
            immediate: ImmediateFrame::NotRequested,
            next_frame_at: init.now,
            frame_interval: frame_interval(init.preview_fps),
            target_fps: init.preview_fps,
            accumulation_ms: init.accumulation_ms,
            skipped_batches: 0,
            processing_ms: 0.0,
            visualization: init.visualization,
            last_configuration_request_id: INITIAL_CONFIGURATION_REQUEST_ID,
            total_events: 0,
            positive_events: 0,
            negative_events: 0,
            total_triggers: 0,
            diagnostic_sequence: 0,
            batch: ReplayBatch::empty(),
            filters,
            export: ReplayExportLifecycle::Idle,
            last_error: None,
            wake_counters: WakeCounters::default(),
            diagnostics: DiagnosticsScheduler::default(),
            rate_window: EventRateWindow::default(),
            staged_batch: None,
            piezo: PiezoState {
                samples: init.piezo_samples,
                index: 0,
                first_sensor_us: None,
                last_frame_us: None,
            },
            lvdt: LvdtState {
                channel: lvdt_channel,
                samples: lvdt_samples,
                source_sample_count: lvdt_source_sample_count,
                sequence: 0,
                emitted: false,
                navigation_generation: None,
                last_cursor_us: None,
                next_index: 0,
            },
        })
    }

    pub fn sync_activity(&mut self, ports: &mut impl ReplayPort) {
        let (activity_on, activity_off) = ports.activity();
        if activity_on != self.activity_on.as_slice() {
            self.activity_on.clear();
            self.activity_on.extend_from_slice(activity_on);
        }
        if activity_off != self.activity_off.as_slice() {
            self.activity_off.clear();
            self.activity_off.extend_from_slice(activity_off);
        }
    }

    pub fn step_targets(&self, ports: &mut impl ReplayPort) -> ReplayStepTargets {
        ports.step_targets(self.timeline.cursor_us)
    }

    pub fn snapshot(&self, targets: ReplayStepTargets) -> ReplaySnapshot<'_> {
        ReplaySnapshot {
            source_path: &self.source_label,
            start_us: self.start_us,
            end_us_inclusive: self.end_us,
            cursor_us: self.timeline.cursor_us,
            playing: self.timeline.playback.is_playing(),
            playback_loop: self.timeline.playback_loop,
            previous_step_target_us: targets.previous_us,
            next_step_target_us: targets.next_us,
            width: self.width,
            height: self.height,
            rate: self.timeline.rate,
            playback: self.timeline.selection,
            filters: self.filters.filters(),
            filters_bypassed: self.filters.filters_bypassed(),
            filter_counts: self.filters.filter_counts(),
            activity_on: &self.activity_on,
            activity_off: &self.activity_off,
        }
    }

    pub fn seek_initial(
        &mut self,
        ports: &mut impl ReplayPort,
        target_us: u64,
    ) -> Result<(), ReplayError> {
        ports.seek(target_us).map_err(ReplayError::InitialSeek)
    }

    pub fn send_initial_messages(
        &mut self,
        ports: &mut impl ReplayPort,
        now: ReplayTime,
        device: Option<&DeviceInfo>,
    ) -> Result<(), ReplayError> {
        let ready = protocol::session_ready(device, 0).map_err(ReplayError::Protocol)?;
        ports.send_control(ready).map_err(ReplayError::Output)?;
        self.sync_activity(ports);
        let targets = self.step_targets(ports);
        let ready = {
            let snapshot = self.snapshot(targets);
            protocol::replay_ready(self.generation, &snapshot).map_err(ReplayError::Protocol)?
        };
        ports.send_control(ready).map_err(ReplayError::Output)?;
        let configuration = protocol::configuration_state_packet(&ConfigurationStatePacket {
            session_generation: self.generation,
            request_id: INITIAL_CONFIGURATION_REQUEST_ID,
            outcome: ConfigurationOutcome::Initial,
            visualization: self.visualization,
            error: None,
        })
        .map_err(ReplayError::Protocol)?;
        ports
            .send_control(configuration)
            .map_err(ReplayError::Output)?;
        self.request_diagnostics(ports, now, DiagnosticsPriority::Forced)
    }

    pub fn playback_range(&self) -> (u64, u64) {
        self.timeline.playback_range(self.start_us, self.end_us)
    }

    pub fn active_playback_bounds(&self) -> (u64, u64) {
        if self.timeline.playback_loop {
            self.playback_range()
        } else {
            (
                self.timeline.playback_start_us,
                self.timeline.playback_end_us,
            )
        }
    }

    pub fn should_loop_now(&self) -> bool {
        self.timeline.should_loop_now()
    }

    pub fn handle_loop_restart(
        &mut self,
        ports: &mut impl ReplayPort,
        now: ReplayTime,
    ) -> Result<(), ReplayError> {
        if !self.timeline.should_loop_now() {
            return Ok(());
        }
        if preview_frame_pending(&self.preview_runtime) {
            self.emit_frame(ports, now)?;
        }
        let (start_us, _) = self.playback_range();
        self.loop_to(ports, now, start_us)
    }

    pub fn loop_to(
        &mut self,
        ports: &mut impl ReplayPort,
        now: ReplayTime,
        start_us: u64,
    ) -> Result<(), ReplayError> {
        self.validate_position_reset(ports)?;
        ports.seek(start_us).map_err(ReplayError::LoopSeek)?;
        self.reset_to_position(
            ports,
            now,
            PositionReset {
                cursor_us: start_us,
                delivered_endpoint_us: start_us,
                immediate: ImmediateFrame::NotRequested,
                output_frame: FrameDisposition::Discard,
            },
        )?;
        self.request_diagnostics(ports, now, DiagnosticsPriority::Forced)
    }

    pub fn validate_position_reset(&self, ports: &mut impl ReplayPort) -> Result<(), ReplayError> {
        ports
            .validate_preview_reset()
            .map_err(ReplayError::PreviewReset)
    }

    pub fn reset_to_position(
        &mut self,
        ports: &mut impl ReplayPort,
        now: ReplayTime,
        reset: PositionReset,
    ) -> Result<(), ReplayError> {
        self.validate_position_reset(ports)?;
        ports.reset_preview().map_err(ReplayError::PreviewReset)?;
        self.filters.reset_temporal();
        self.preview_runtime.set_data(false);
        if reset.output_frame == FrameDisposition::Discard {
            ports.discard_frame();
        }
        self.timeline.cursor_us = reset.cursor_us;
        self.timeline.delivered_endpoint_us = Some(reset.delivered_endpoint_us);
        self.timeline.source = SourceState::Active;
        self.immediate = reset.immediate;
        self.timeline.navigation_generation = self.timeline.navigation_generation.saturating_add(1);
        self.rate_window.reset();
        self.timeline.reset_pacing(now);
        Ok(())
    }

    pub fn publish_due_diagnostics(
        &mut self,
        ports: &mut impl ReplayPort,
        now: ReplayTime,
    ) -> Result<(), ReplayError> {
        let Some(ticket) = self.diagnostics.take(now) else {
            return Ok(());
        };
        self.send_diagnostics(ports)?;
        self.diagnostics.complete(now, ticket);
        Ok(())
    }

    pub fn request_diagnostics(
        &mut self,
        ports: &mut impl ReplayPort,
        now: ReplayTime,
        priority: DiagnosticsPriority,
    ) -> Result<(), ReplayError> {
        self.diagnostics.request(now, priority);
        self.publish_due_diagnostics(ports, now)
    }

    pub fn flush_diagnostics(
        &mut self,
        ports: &mut impl ReplayPort,
        now: ReplayTime,
    ) -> Result<(), ReplayError> {
        self.diagnostics.flush(now);
        self.publish_due_diagnostics(ports, now)
    }

    fn send_diagnostics(&mut self, ports: &mut impl ReplayPort) -> Result<(), ReplayError> {
        let stats = ports.preview_stats();
        let rates = self.rate_window.rates();
        self.diagnostic_sequence = self.diagnostic_sequence.saturating_add(1);
        let packet = protocol::diagnostics_packet(&ReplayDiagnostics {
            session_generation: self.generation,
            diagnostic_sequence: self.diagnostic_sequence,
            sensor_clock_us: match stats.sensor_clock_us {
                Some(sensor_clock_us) => sensor_clock_us,
                None => self.timeline.cursor_us,
            },
            total_events: self.total_events,
            positive_events: self.positive_events,
            negative_events: self.negative_events,
            total_rate_hz: rates.total_hz,
            positive_rate_hz: rates.positive_hz,
            negative_rate_hz: rates.negative_hz,
            preview_sequence: stats.frames_built,
            preview_fps: self.target_fps,
            accumulation_ms: self.accumulation_ms,
            preview_paused: self.preview_runtime.is_paused(),
            skipped_batches: self.skipped_batches,
            processing_ms: self.processing_ms,
            representative_window: representative_window_report(&self.rate_window),
        })
        .map_err(ReplayError::Protocol)?;
        ports.send_control(packet).map_err(ReplayError::Output)
    }

    pub fn send_error(
        &mut self,
        ports: &mut impl ReplayPort,
        category: DiagnosticCategory,
        message: &str,
    ) -> Result<(), ReplayError> {
        let packet = protocol::session_error(category, message).map_err(ReplayError::Protocol)?;
        ports.send_control(packet).map_err(ReplayError::Output)
    }

    pub fn fail(
        &mut self,
        ports: &mut impl ReplayPort,
        category: DiagnosticCategory,
        message: &str,
    ) -> Result<(), ReplayError> {
        self.last_error = Some(message.to_owned());
        self.send_error(ports, category, message)
    }

    pub fn handle_control_event(
        &mut self,
        ports: &mut impl ReplayPort,
        now: ReplayTime,
        event: ReplayControlEvent,
    ) -> Result<ReplayControlAction, ReplayError> {
        match event {
            ReplayControlEvent::Eof => Ok(ReplayControlAction::Stop),
            ReplayControlEvent::OutputFailed(message) => {
                self.last_error = Some(message);
                Ok(ReplayControlAction::Stop)
            }
            ReplayControlEvent::ExportFinished(_) => Ok(ReplayControlAction::Continue),
            ReplayControlEvent::DecodeError {
                category,
                message,
                fatal,
            } => {
                self.send_error(ports, category, &message)?;
                if fatal {
                    self.last_error = Some(message);
                    Ok(ReplayControlAction::Stop)
                } else {
                    Ok(ReplayControlAction::Continue)
                }
            }
            ReplayControlEvent::Message(ControlMessage::Command(command)) => match command.kind {
                CommandKind::StartRecording => {
                    self.send_error(
                        ports,
                        DiagnosticCategory::Recording,
                        "recording is unavailable during replay",
                    )?;
                    Ok(ReplayControlAction::Continue)
                }
                CommandKind::StopRecording => Ok(ReplayControlAction::Continue),
                CommandKind::PausePreview => {
                    self.preview_runtime.pause();
                    self.immediate = ImmediateFrame::NotRequested;
                    self.request_diagnostics(ports, now, DiagnosticsPriority::Forced)?;
                    Ok(ReplayControlAction::Continue)
                }
                CommandKind::ResumePreview => {
                    self.preview_runtime.resume();
                    self.immediate = ImmediateFrame::Requested;
                    self.request_diagnostics(ports, now, DiagnosticsPriority::Forced)?;
                    Ok(ReplayControlAction::Continue)
                }
                CommandKind::Shutdown => Ok(ReplayControlAction::Stop),
                CommandKind::EnableRerun | CommandKind::DisableRerun => {
                    self.send_error(
                        ports,
                        DiagnosticCategory::Visualization,
                        "Rerun controls are not implemented in the native replay worker",
                    )?;
                    Ok(ReplayControlAction::Continue)
                }
                CommandKind::StartHotPixelBaseline | CommandKind::StopHotPixelBaseline => {
                    self.send_error(
                        ports,
                        DiagnosticCategory::HotPixel,
                        "hot-pixel baselines require a live camera source",
                    )?;
                    Ok(ReplayControlAction::Continue)
                }
                CommandKind::ReconnectPiezo => {
                    self.send_error(
                        ports,
                        DiagnosticCategory::PiezoReconnect,
                        "piezo reconnect requires a live camera source",
                    )?;
                    Ok(ReplayControlAction::Continue)
                }
            },
            ReplayControlEvent::Message(ControlMessage::Configuration(request)) => {
                self.handle_configuration(ports, now, request)?;
                Ok(ReplayControlAction::Continue)
            }
            ReplayControlEvent::Message(ControlMessage::Replay(command)) => {
                self.handle_replay_command(ports, now, command)?;
                Ok(ReplayControlAction::Continue)
            }
            ReplayControlEvent::Message(ControlMessage::ExportCancel {
                generation,
                request_id,
            }) => {
                if generation == self.generation
                    && self.export.matches_cancel(generation, request_id)
                {
                    ports.cancel_export();
                    if let ReplayExportLifecycle::Active { cancelled, .. } = &mut self.export {
                        *cancelled = true;
                    }
                }
                Ok(ReplayControlAction::Continue)
            }
        }
    }

    pub fn handle_configuration(
        &mut self,
        ports: &mut impl ReplayPort,
        now: ReplayTime,
        request: DisplayConfigurationRequest,
    ) -> Result<(), ReplayError> {
        if request.session_generation != self.generation {
            self.send_error(
                ports,
                DiagnosticCategory::Configuration,
                "configuration session generation is stale",
            )?;
            return Ok(());
        }
        if request.request_id <= self.last_configuration_request_id {
            self.send_error(
                ports,
                DiagnosticCategory::Configuration,
                "configuration request id is stale",
            )?;
            return Ok(());
        }
        if !request.runtime_state_unchanged {
            self.last_configuration_request_id = request.request_id;
            self.send_configuration(
                ports,
                request.request_id,
                ConfigurationOutcome::Rejected,
                self.visualization,
                Some("display-only request cannot change sensor, transport, or recording state"),
            )?;
            return Ok(());
        }
        if request.visualization == self.visualization {
            self.last_configuration_request_id = request.request_id;
            self.send_configuration(
                ports,
                request.request_id,
                ConfigurationOutcome::Rejected,
                self.visualization,
                Some("sensor configuration is unavailable for replay"),
            )?;
            return Ok(());
        }
        if !(1..=MAX_REPLAY_ACCUMULATION_MS).contains(&request.visualization.accumulation_ms) {
            self.last_configuration_request_id = request.request_id;
            self.send_configuration(
                ports,
                request.request_id,
                ConfigurationOutcome::Rejected,
                self.visualization,
                Some("display accumulation is outside preview bounds"),
            )?;
            return Ok(());
        }
        ports
            .set_preview_accumulation_ms(request.visualization.accumulation_ms)
            .map_err(ReplayError::PreviewSettings)?;
        self.last_configuration_request_id = request.request_id;
        self.visualization = request.visualization;
        self.accumulation_ms = request.visualization.accumulation_ms;
        self.target_fps = f64::from(request.visualization.target_fps);
        self.frame_interval = frame_interval(self.target_fps);
        self.next_frame_at = now;
        self.immediate = ImmediateFrame::Requested;
        self.send_configuration(
            ports,
            request.request_id,
            ConfigurationOutcome::Applied,
            self.visualization,
            None,
        )?;
        self.request_diagnostics(ports, now, DiagnosticsPriority::Forced)
    }

    fn send_configuration(
        &self,
        ports: &mut impl ReplayPort,
        request_id: u64,
        outcome: ConfigurationOutcome,
        visualization: VisualizationSettings,
        error: Option<&'static str>,
    ) -> Result<(), ReplayError> {
        let packet = protocol::configuration_state_packet(&ConfigurationStatePacket {
            session_generation: self.generation,
            request_id,
            outcome,
            visualization,
            error,
        })
        .map_err(ReplayError::Protocol)?;
        ports.send_control(packet).map_err(ReplayError::Output)
    }

    pub fn handle_replay_command(
        &mut self,
        ports: &mut impl ReplayPort,
        now: ReplayTime,
        command: ReplayCommand,
    ) -> Result<(), ReplayError> {
        let ReplayCommand {
            generation,
            request_id,
            source_generation,
            input_path,
            operation,
        } = command;
        if generation != self.generation {
            return self.send_rejected(
                ports,
                generation,
                request_id,
                "replay session generation is stale",
            );
        }
        if source_generation != 0 && source_generation != self.generation {
            return self.send_rejected(
                ports,
                generation,
                request_id,
                "replay source generation is stale",
            );
        }
        let Some(input_path) = input_path.as_deref() else {
            return self.send_rejected(
                ports,
                generation,
                request_id,
                "replay request source path is missing",
            );
        };
        let canonical = ports.canonicalize_path(input_path);
        if !matches!(&operation, ReplayOperation::RelocateSource) && canonical != self.source_path {
            return self.send_rejected(
                ports,
                generation,
                request_id,
                "replay request source path does not match the active recording",
            );
        }
        match operation {
            ReplayOperation::SetPlaybackLoop { enabled } => {
                if enabled {
                    let (start_us, end_us) = self.playback_range();
                    if self.timeline.playback.is_playing()
                        && (self.timeline.cursor_us < start_us
                            || self.timeline.cursor_us >= end_us
                            || self.timeline.source == SourceState::Exhausted)
                    {
                        self.validate_position_reset(ports)?;
                        self.timeline.playback_loop = enabled;
                        return self.apply_seek(ports, now, request_id, start_us, start_us);
                    }
                } else if self.timeline.source == SourceState::Exhausted
                    && self.timeline.cursor_us < self.timeline.playback_end_us
                {
                    self.validate_position_reset(ports)?;
                    self.timeline.playback_loop = enabled;
                    return self.apply_seek(
                        ports,
                        now,
                        request_id,
                        self.timeline.cursor_us,
                        self.timeline.cursor_us,
                    );
                }
                self.timeline.playback_loop = enabled;
                self.send_applied(ports, now, request_id, false)
            }
            ReplayOperation::SetPlayback { playing } => {
                let (playback_start_us, playback_end_us) = self.active_playback_bounds();
                if playing
                    && (self.timeline.source == SourceState::Exhausted
                        || self.timeline.cursor_us >= playback_end_us
                        || (self.timeline.playback_loop
                            && self.timeline.cursor_us < playback_start_us))
                {
                    self.validate_position_reset(ports)?;
                    self.timeline.playback = Playback::Playing;
                    return self.apply_seek(
                        ports,
                        now,
                        request_id,
                        playback_start_us,
                        playback_start_us,
                    );
                }
                self.timeline.playback = Playback::from_playing(playing);
                if self.timeline.playback.is_playing() {
                    self.timeline.reset_pacing(now);
                    self.immediate = ImmediateFrame::Requested;
                }
                self.send_applied(ports, now, request_id, false)
            }
            ReplayOperation::SetRate { rate } => {
                if !rate.is_finite() || !(MIN_PLAYBACK_RATE..=MAX_PLAYBACK_RATE).contains(&rate) {
                    return self.send_rejected(
                        ports,
                        generation,
                        request_id,
                        "playback rate is outside the supported range",
                    );
                }
                self.timeline.rate = rate;
                self.timeline.reset_pacing(now);
                self.send_applied(ports, now, request_id, false)
            }
            ReplayOperation::Seek { sensor_time_us } => {
                self.apply_seek(ports, now, request_id, sensor_time_us, sensor_time_us)
            }
            ReplayOperation::StepBackward {
                from_sensor_time_us,
                to_sensor_time_us,
            } => self.apply_step(
                ports,
                now,
                request_id,
                false,
                from_sensor_time_us,
                to_sensor_time_us,
            ),
            ReplayOperation::StepForward {
                from_sensor_time_us,
                to_sensor_time_us,
            } => self.apply_step(
                ports,
                now,
                request_id,
                true,
                from_sensor_time_us,
                to_sensor_time_us,
            ),
            ReplayOperation::SetInPoint { sensor_time_us } => {
                if !(self.start_us..=self.end_us).contains(&sensor_time_us) {
                    return self.send_rejected(
                        ports,
                        generation,
                        request_id,
                        "sensor time is outside the indexed recording bounds",
                    );
                }
                let selection = match self.timeline.selection.with_in_point(sensor_time_us) {
                    Ok(selection) => selection,
                    Err(_) => {
                        return self.send_rejected(
                            ports,
                            generation,
                            request_id,
                            "in point must precede the exclusive out point",
                        );
                    }
                };
                if self.timeline.playback_loop && self.timeline.playback.is_playing() {
                    let (start_us, end_us) =
                        self.timeline
                            .playback_range_with(selection, self.start_us, self.end_us);
                    if self.timeline.cursor_us < start_us
                        || self.timeline.cursor_us >= end_us
                        || self.timeline.source == SourceState::Exhausted
                    {
                        self.validate_position_reset(ports)?;
                        self.timeline.selection = selection;
                        return self.apply_seek(ports, now, request_id, start_us, start_us);
                    }
                }
                self.timeline.selection = selection;
                self.send_applied(ports, now, request_id, false)
            }
            ReplayOperation::SetOutPoint { end_us_exclusive } => {
                if !(u128::from(self.start_us) < end_us_exclusive
                    && end_us_exclusive <= u128::from(self.end_us) + 1)
                {
                    return self.send_rejected(
                        ports,
                        generation,
                        request_id,
                        "exclusive out point is outside the sensor-time range",
                    );
                }
                let selection = match self
                    .timeline
                    .selection
                    .with_out_point_exclusive(end_us_exclusive)
                {
                    Ok(selection) => selection,
                    Err(_) => {
                        return self.send_rejected(
                            ports,
                            generation,
                            request_id,
                            "exclusive out point must follow the in point",
                        );
                    }
                };
                if self.timeline.playback_loop && self.timeline.playback.is_playing() {
                    let (start_us, end_us) =
                        self.timeline
                            .playback_range_with(selection, self.start_us, self.end_us);
                    if self.timeline.cursor_us < start_us
                        || self.timeline.cursor_us >= end_us
                        || self.timeline.source == SourceState::Exhausted
                    {
                        self.validate_position_reset(ports)?;
                        self.timeline.selection = selection;
                        return self.apply_seek(ports, now, request_id, start_us, start_us);
                    }
                }
                self.timeline.selection = selection;
                self.send_applied(ports, now, request_id, false)
            }
            ReplayOperation::SetRange {
                start_us,
                end_us_exclusive,
            } => {
                if !(self.start_us <= start_us
                    && u128::from(start_us) < end_us_exclusive
                    && end_us_exclusive <= u128::from(self.end_us) + 1)
                {
                    return self.send_rejected(
                        ports,
                        generation,
                        request_id,
                        "half-open range must be nonempty and inside the indexed recording",
                    );
                }
                self.timeline.selection = protocol::PlaybackSelection::Committed(
                    SensorTimeRange::new(start_us, end_us_exclusive).map_err(|error| {
                        ReplayError::Command(ReplayCommandError::InvalidRange(error))
                    })?,
                );
                self.send_applied(ports, now, request_id, false)
            }
            ReplayOperation::SelectRange {
                start_us,
                end_us_exclusive,
            } => {
                if !(self.start_us <= start_us
                    && u128::from(start_us) < end_us_exclusive
                    && end_us_exclusive <= u128::from(self.end_us) + 1)
                {
                    return self.send_rejected(
                        ports,
                        generation,
                        request_id,
                        "half-open range must be nonempty and inside the indexed recording",
                    );
                }
                let selection = protocol::PlaybackSelection::Committed(
                    SensorTimeRange::new(start_us, end_us_exclusive).map_err(|error| {
                        ReplayError::Command(ReplayCommandError::InvalidRange(error))
                    })?,
                );
                self.validate_position_reset(ports)?;
                self.timeline.selection = selection;
                self.apply_seek(ports, now, request_id, start_us, start_us)
            }
            ReplayOperation::SetFilters {
                filters,
                preserve_original_events,
            } => {
                if !preserve_original_events {
                    return self.send_rejected(
                        ports,
                        generation,
                        request_id,
                        "replay filters cannot replace original source events",
                    );
                }
                match self.filters.prepare(FilterChange::Set(filters)) {
                    Ok(next_filters) => {
                        self.refresh_after_filter_change(ports, now, request_id, next_filters)
                    }
                    Err(error) => {
                        self.send_rejected(ports, generation, request_id, &error.to_string())
                    }
                }
            }
            ReplayOperation::SetBypass {
                bypassed,
                preserve_original_events,
            } => {
                if !preserve_original_events {
                    return self.send_rejected(
                        ports,
                        generation,
                        request_id,
                        "filter bypass cannot replace original source events",
                    );
                }
                match self.filters.prepare(FilterChange::Bypass(bypassed)) {
                    Ok(next_filters) => {
                        self.refresh_after_filter_change(ports, now, request_id, next_filters)
                    }
                    Err(error) => {
                        self.send_rejected(ports, generation, request_id, &error.to_string())
                    }
                }
            }
            ReplayOperation::ResetFilters {
                preserve_original_events,
            } => {
                if !preserve_original_events {
                    return self.send_rejected(
                        ports,
                        generation,
                        request_id,
                        "filter reset cannot replace original source events",
                    );
                }
                match self.filters.prepare(FilterChange::Reset) {
                    Ok(next_filters) => {
                        self.refresh_after_filter_change(ports, now, request_id, next_filters)
                    }
                    Err(error) => {
                        self.send_rejected(ports, generation, request_id, &error.to_string())
                    }
                }
            }
            ReplayOperation::ExportClip {
                start_us,
                end_us_exclusive,
                clip_mode,
                output_path,
                filters,
            } => self.start_export(
                ports,
                request_id,
                source_generation,
                start_us,
                end_us_exclusive,
                clip_mode,
                output_path.as_deref(),
                filters,
            ),
            ReplayOperation::RelocateSource => {
                self.relocate_source(ports, now, request_id, input_path)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_step(
        &mut self,
        ports: &mut impl ReplayPort,
        now: ReplayTime,
        request_id: u64,
        forward: bool,
        from_sensor_time_us: u64,
        to_sensor_time_us: u64,
    ) -> Result<(), ReplayError> {
        let targets = ports.step_targets(self.timeline.cursor_us);
        let target = if forward {
            targets.next_us
        } else {
            targets.previous_us
        };
        if from_sensor_time_us != self.timeline.cursor_us || target != Some(to_sensor_time_us) {
            return self.send_rejected(
                ports,
                self.generation,
                request_id,
                "step source or target does not match the acknowledged timeline",
            );
        }
        let Some(target) = target else {
            return self.send_rejected(
                ports,
                self.generation,
                request_id,
                "step source or target does not match the acknowledged timeline",
            );
        };
        self.apply_seek(ports, now, request_id, target, target)
    }

    fn relocate_source(
        &mut self,
        ports: &mut impl ReplayPort,
        now: ReplayTime,
        request_id: u64,
        requested_path: &str,
    ) -> Result<(), ReplayError> {
        if self.export.is_active() {
            return self.send_rejected(
                ports,
                self.generation,
                request_id,
                "cannot relocate the replay source while a clip export is active",
            );
        }
        let probe = match ports.probe_relocation(requested_path) {
            Ok(probe) => probe,
            Err(error) => {
                return self.send_rejected(
                    ports,
                    self.generation,
                    request_id,
                    &format!("replay source relocation failed: {error}"),
                );
            }
        };
        let token = probe.token;
        if probe.width != self.width
            || probe.height != self.height
            || probe.start_us != self.start_us
            || probe.end_us != self.end_us
        {
            ports.abort_relocation(token);
            return self.send_rejected(
                ports,
                self.generation,
                request_id,
                "relocated recording does not match the active replay source",
            );
        }
        let cursor_us = self.timeline.cursor_us.clamp(self.start_us, self.end_us);
        if let Err(error) = ports.seek_relocation(token, cursor_us) {
            ports.abort_relocation(token);
            return self.send_rejected(
                ports,
                self.generation,
                request_id,
                &format!("replay seek failed: {error}"),
            );
        }
        if let Err(error) = self.validate_position_reset(ports) {
            ports.abort_relocation(token);
            return Err(error);
        }
        if let Err(error) = self.reset_to_position(
            ports,
            now,
            PositionReset {
                cursor_us,
                delivered_endpoint_us: cursor_us,
                immediate: ImmediateFrame::Requested,
                output_frame: FrameDisposition::Keep,
            },
        ) {
            ports.abort_relocation(token);
            return Err(error);
        }
        if let Err(error) = ports.commit_relocation(token) {
            return self.send_rejected(
                ports,
                self.generation,
                request_id,
                &format!("replay source relocation failed: {error}"),
            );
        }
        self.source_path = probe.source_path;
        self.source_label = probe.source_label;
        self.sync_activity(ports);
        self.send_applied(ports, now, request_id, false)
    }

    fn apply_seek(
        &mut self,
        ports: &mut impl ReplayPort,
        now: ReplayTime,
        request_id: u64,
        target_us: u64,
        acknowledged_us: u64,
    ) -> Result<(), ReplayError> {
        if !(self.start_us..=self.end_us).contains(&target_us) {
            return self.send_rejected(
                ports,
                self.generation,
                request_id,
                "sensor time is outside the indexed recording bounds",
            );
        }
        self.validate_position_reset(ports)?;
        if let Err(error) = ports.seek(target_us) {
            return self.send_rejected(
                ports,
                self.generation,
                request_id,
                &format!("replay seek failed: {error}"),
            );
        }
        self.reset_to_position(
            ports,
            now,
            PositionReset {
                cursor_us: acknowledged_us,
                delivered_endpoint_us: acknowledged_us,
                immediate: ImmediateFrame::Requested,
                output_frame: FrameDisposition::Discard,
            },
        )?;
        self.send_applied(ports, now, request_id, true)
    }

    fn refresh_after_filter_change(
        &mut self,
        ports: &mut impl ReplayPort,
        now: ReplayTime,
        request_id: u64,
        next_filters: FilterState,
    ) -> Result<(), ReplayError> {
        let cursor_us = self.timeline.cursor_us;
        self.validate_position_reset(ports)?;
        if let Err(error) = ports.seek(cursor_us) {
            return self.send_rejected(
                ports,
                self.generation,
                request_id,
                &format!("replay seek failed: {error}"),
            );
        }
        self.reset_to_position(
            ports,
            now,
            PositionReset {
                cursor_us,
                delivered_endpoint_us: cursor_us,
                immediate: ImmediateFrame::Requested,
                output_frame: FrameDisposition::Discard,
            },
        )?;
        self.filters = next_filters;
        match ports.read_batch(&mut self.batch) {
            Ok(true) => {
                self.accept_batch(ports)?;
            }
            Ok(false) => {}
            Err(error) => {
                return self.send_rejected(
                    ports,
                    self.generation,
                    request_id,
                    &format!("replay read failed: {error}"),
                );
            }
        }
        self.send_applied(ports, now, request_id, true)
    }

    fn send_applied(
        &mut self,
        ports: &mut impl ReplayPort,
        now: ReplayTime,
        request_id: u64,
        temporal_state_reset: bool,
    ) -> Result<(), ReplayError> {
        let targets = self.step_targets(ports);
        let packet = {
            let snapshot = self.snapshot(targets);
            protocol::replay_result(
                self.generation,
                request_id,
                true,
                temporal_state_reset,
                None,
                Some(&snapshot),
            )
            .map_err(ReplayError::Protocol)?
        };
        ports.send_control(packet).map_err(ReplayError::Output)?;
        self.request_diagnostics(ports, now, DiagnosticsPriority::Forced)
    }

    fn send_rejected(
        &mut self,
        ports: &mut impl ReplayPort,
        generation: u64,
        request_id: u64,
        message: &str,
    ) -> Result<(), ReplayError> {
        let packet =
            protocol::replay_result(generation, request_id, false, false, Some(message), None)
                .map_err(ReplayError::Protocol)?;
        ports.send_control(packet).map_err(ReplayError::Output)
    }

    #[allow(clippy::too_many_arguments)]
    fn start_export(
        &mut self,
        ports: &mut impl ReplayPort,
        request_id: u64,
        source_generation: u64,
        start_us: u64,
        end_us_exclusive: u128,
        clip_mode: wire::ClipExportMode,
        output_path: Option<&str>,
        requested_filters: Vec<event_filters::FilterSpec>,
    ) -> Result<(), ReplayError> {
        self.poll_export(ports)?;
        if self.export.is_active() {
            return self.send_rejected(
                ports,
                self.generation,
                request_id,
                "another clip export is already in progress",
            );
        }
        let Some(output) = output_path.filter(|path| !path.is_empty()) else {
            return self.send_rejected(
                ports,
                self.generation,
                request_id,
                "clip export requires an output path",
            );
        };
        if source_generation != 0 && source_generation != self.generation {
            return self.send_rejected(
                ports,
                self.generation,
                request_id,
                "clip export source generation is stale",
            );
        }
        let Some(mode) = ReplayClipMode::from_wire(clip_mode) else {
            return self.send_rejected(
                ports,
                self.generation,
                request_id,
                "clip export mode is unknown",
            );
        };
        if start_us < self.start_us
            || end_us_exclusive <= u128::from(start_us)
            || end_us_exclusive > u128::from(self.end_us) + 1
        {
            return self.send_rejected(
                ports,
                self.generation,
                request_id,
                "clip range must be nonempty and inside the indexed recording",
            );
        }
        let Ok(end_us_exclusive) = u64::try_from(end_us_exclusive) else {
            return self.send_rejected(
                ports,
                self.generation,
                request_id,
                "clip range end exceeds the supported export sensor range",
            );
        };
        if mode == ReplayClipMode::FilteredDerived && requested_filters.is_empty() {
            return self.send_rejected(
                ports,
                self.generation,
                request_id,
                "filtered exports require at least one explicit filter",
            );
        }
        let request = ReplayExportRequest {
            request_id,
            generation: self.generation,
            input_path: self.source_path.clone(),
            output_path: PathBuf::from(output),
            start_us,
            end_us_exclusive,
            clip_mode: mode,
            filters: requested_filters,
        };
        ports
            .start_export(request)
            .map_err(ReplayError::ExportStart)?;
        self.export = ReplayExportLifecycle::Active {
            request_id,
            generation: self.generation,
            cancelled: false,
        };
        Ok(())
    }

    pub fn poll_export(&mut self, ports: &mut impl ReplayPort) -> Result<(), ReplayError> {
        let polled = match ports.poll_export() {
            Ok(polled) => polled,
            Err(error) => {
                self.export = ReplayExportLifecycle::Idle;
                return Err(ReplayError::ExportPoll(error));
            }
        };
        match polled {
            Some(completion) => self.handle_export_completion(completion),
            None => Ok(()),
        }
    }

    pub fn handle_export_completion(
        &mut self,
        completion: ReplayExportCompletion,
    ) -> Result<(), ReplayError> {
        match self.export {
            ReplayExportLifecycle::Active { request_id, .. }
                if request_id == completion.request_id =>
            {
                self.export = ReplayExportLifecycle::Idle;
                completion.result.map_err(ReplayError::ExportChild)
            }
            _ => Ok(()),
        }
    }

    pub fn close_export(&mut self, ports: &mut impl ReplayPort) -> Result<(), ReplayError> {
        if !self.export.is_active() {
            return Ok(());
        }
        self.export = ReplayExportLifecycle::Idle;
        ports.cancel_export();
        ports.join_export().map_err(ReplayError::ExportClose)
    }

    pub fn poll_index_failure(
        &mut self,
        ports: &mut impl ReplayPort,
    ) -> Result<Option<String>, ReplayError> {
        let poll = ports.poll_index();
        if poll.activity_changed {
            self.sync_activity(ports);
        }
        Ok(poll.failure)
    }

    pub fn latch_output_failure(&mut self, ports: &impl ReplayPort) -> bool {
        if let Some(error) = ports.output_failure() {
            self.last_error = Some(error);
            true
        } else {
            false
        }
    }

    pub fn should_read_batch(&self) -> bool {
        self.timeline.source != SourceState::Exhausted
            && (self.timeline.playback.is_playing() || self.immediate == ImmediateFrame::Requested)
    }

    pub fn begin_batch(
        &mut self,
        ports: &mut impl ReplayPort,
        now: ReplayTime,
    ) -> Result<ReplayBatchStep, ReplayError> {
        self.staged_batch = None;
        match ports.read_batch(&mut self.batch) {
            Ok(true) => {
                let (playback_start_us, playback_end_us) = self.active_playback_bounds();
                if self.timeline.playback_loop && self.batch.sensor_clock_us < playback_start_us {
                    return Ok(ReplayBatchStep::Skipped);
                }
                let endpoint_us = self.batch.sensor_clock_us.min(playback_end_us);
                self.staged_batch = Some(StagedBatch {
                    endpoint_us,
                    navigation_generation: self.timeline.navigation_generation,
                });
                Ok(ReplayBatchStep::Staged)
            }
            Ok(false) => {
                if let Err(error) = ports.index_now() {
                    self.fail(
                        ports,
                        DiagnosticCategory::Acquisition,
                        &format!("replay index failed: {error}"),
                    )?;
                    return Ok(ReplayBatchStep::Failed);
                }
                self.timeline.source = SourceState::Exhausted;
                self.request_diagnostics(ports, now, DiagnosticsPriority::Forced)?;
                Ok(ReplayBatchStep::Exhausted)
            }
            Err(error) => {
                self.fail(
                    ports,
                    DiagnosticCategory::Acquisition,
                    &format!("replay read failed: {error}"),
                )?;
                Ok(ReplayBatchStep::Failed)
            }
        }
    }

    pub fn pacing_step(
        &mut self,
        ports: &mut impl ReplayPort,
        now: ReplayTime,
    ) -> Result<ReplayPacingDecision, ReplayError> {
        self.publish_due_diagnostics(ports, now)?;
        let Some(staged) = self.staged_batch else {
            return Ok(ReplayPacingDecision::Ready);
        };
        if staged.navigation_generation != self.timeline.navigation_generation {
            return Ok(ReplayPacingDecision::Interrupted);
        }
        if !self.timeline.playback.is_playing() {
            return Ok(ReplayPacingDecision::Ready);
        }
        let deadline = self.timeline.pacing_deadline(staged.endpoint_us);
        if now >= deadline {
            return Ok(ReplayPacingDecision::Ready);
        }
        if self.should_emit_frame_at(now) {
            return Ok(ReplayPacingDecision::FrameDue);
        }
        let (deadline, kind) = self.pacing_wait_deadline(deadline);
        Ok(ReplayPacingDecision::Wait { deadline, kind })
    }

    fn pacing_wait_deadline(&self, pacing_deadline: ReplayTime) -> (ReplayTime, ReplayWaitKind) {
        let mut deadline = pacing_deadline;
        let mut kind = ReplayWaitKind::Pacing;
        if preview_frame_pending(&self.preview_runtime) && self.next_frame_at < deadline {
            deadline = self.next_frame_at;
            kind = ReplayWaitKind::Frame;
        }
        if let Some(pending) = self.diagnostics.pending_deadline()
            && pending < deadline
        {
            deadline = pending;
            kind = ReplayWaitKind::Diagnostics;
        }
        (deadline, kind)
    }

    pub fn finish_pacing(
        &mut self,
        ports: &mut impl ReplayPort,
        _now: ReplayTime,
    ) -> Result<(), ReplayError> {
        let Some(staged) = self.staged_batch.take() else {
            return Ok(());
        };
        if staged.navigation_generation == self.timeline.navigation_generation {
            self.accept_batch(ports)?;
        }
        Ok(())
    }

    pub fn clear_staged_batch(&mut self) {
        self.staged_batch = None;
    }

    pub fn has_staged_batch(&self) -> bool {
        self.staged_batch.is_some()
    }

    pub fn staged_batch_navigation_changed(&self) -> bool {
        self.staged_batch.is_some_and(|staged| {
            staged.navigation_generation != self.timeline.navigation_generation
        })
    }

    pub fn normalize_after_batch(&mut self) {
        if self.immediate == ImmediateFrame::Requested
            && !self.preview_runtime.has_data()
            && (self.preview_runtime.is_paused() || self.timeline.source == SourceState::Exhausted)
        {
            self.immediate = ImmediateFrame::NotRequested;
        }
        if self.timeline.playback_loop
            && self.timeline.playback.is_playing()
            && self.timeline.cursor_us >= self.playback_range().1
        {
            self.timeline.source = SourceState::Exhausted;
        }
    }

    pub fn should_emit_frame_at(&self, now: ReplayTime) -> bool {
        frame_due(
            &self.preview_runtime,
            self.immediate,
            self.next_frame_at,
            now,
        )
    }

    pub fn should_emit_frame(&self, now: ReplayTime) -> bool {
        self.should_emit_frame_at(now)
    }

    pub fn wait_plan(&self, now: ReplayTime) -> ReplayWaitPlan {
        let base = replay_wait_plan(
            self.immediate,
            self.timeline.playback,
            self.timeline.playback_loop,
            self.timeline.source,
            &self.preview_runtime,
            self.next_frame_at,
            now,
        );
        match (base, self.diagnostics.pending_deadline()) {
            (ReplayWaitPlan::Immediate, _) => ReplayWaitPlan::Immediate,
            (plan, None) => plan,
            (ReplayWaitPlan::Until { deadline, kind }, Some(pending)) => {
                let chosen = deadline.min(pending);
                if chosen <= now {
                    ReplayWaitPlan::Immediate
                } else {
                    let chosen_kind = if pending < deadline {
                        ReplayWaitKind::Diagnostics
                    } else {
                        kind
                    };
                    ReplayWaitPlan::Until {
                        deadline: chosen,
                        kind: chosen_kind,
                    }
                }
            }
            (ReplayWaitPlan::Idle, Some(pending)) => {
                ReplayWaitPlan::from_deadline(pending, now, ReplayWaitKind::Diagnostics)
            }
        }
    }

    pub fn accept_batch(&mut self, ports: &mut impl ReplayPort) -> Result<(), ReplayError> {
        let (playback_start_us, playback_end_us) = self.active_playback_bounds();
        if self.timeline.playback_loop {
            self.batch
                .events
                .retain(|event| event.t_us >= playback_start_us && event.t_us <= playback_end_us);
            self.batch.triggers.retain(|trigger| {
                trigger.t_us >= playback_start_us && trigger.t_us <= playback_end_us
            });
            self.batch.sensor_clock_us = self
                .batch
                .sensor_clock_us
                .clamp(playback_start_us, playback_end_us);
        } else if self.batch.sensor_clock_us > playback_end_us {
            self.batch
                .events
                .retain(|event| event.t_us <= playback_end_us);
            self.batch
                .triggers
                .retain(|trigger| trigger.t_us <= playback_end_us);
            self.batch.sensor_clock_us = playback_end_us;
        }
        self.filters
            .apply(&mut self.batch.events, self.generation)
            .map_err(ReplayError::Filter)?;
        let clock_us = self.batch.sensor_clock_us;
        let event_count = self.batch.events.len() as u64;
        let mut positive = 0_u64;
        let mut newest_event_us = None;
        for event in &self.batch.events {
            if event.on {
                positive = positive.saturating_add(1);
            }
            newest_event_us =
                Some(newest_event_us.map_or(event.t_us, |current: u64| current.max(event.t_us)));
            self.rate_window.observe_event(event.t_us, event.on);
        }
        let negative = event_count.saturating_sub(positive);
        self.total_events = self.total_events.saturating_add(event_count);
        self.total_triggers = self
            .total_triggers
            .saturating_add(self.batch.triggers.len() as u64);
        self.positive_events = self.positive_events.saturating_add(positive);
        self.negative_events = self.negative_events.saturating_add(negative);
        let latest_sensor_clock_us =
            newest_event_us.map_or(clock_us, |newest| clock_us.max(newest));
        self.rate_window.advance_to(latest_sensor_clock_us);
        if self.preview_runtime.is_paused() {
            self.skipped_batches = self.skipped_batches.saturating_add(1);
        } else {
            ports
                .preview_update(&mut self.batch)
                .map_err(ReplayError::PreviewUpdate)?;
            self.preview_runtime.set_data(true);
            self.preview_runtime.mark_dirty();
        }
        self.timeline.delivered_endpoint_us = Some(clock_us);
        if self.timeline.playback.is_playing() {
            self.timeline.cursor_us = clock_us;
        }
        Ok(())
    }

    pub fn emit_frame(
        &mut self,
        ports: &mut impl ReplayPort,
        now: ReplayTime,
    ) -> Result<(), ReplayError> {
        if !self.preview_runtime.has_data() {
            self.immediate = ImmediateFrame::NotRequested;
            return Ok(());
        }
        let mut frame = ports.preview_frame().map_err(ReplayError::PreviewFrame)?;
        if self.immediate == ImmediateFrame::Requested
            || frame.sensor_clock_us < self.start_us
            || frame.sensor_clock_us > self.end_us
        {
            frame.sensor_clock_us = self.timeline.cursor_us;
        }
        if self.timeline.playback_loop {
            let (start_us, end_us) = self.playback_range();
            frame.sensor_clock_us = frame.sensor_clock_us.clamp(start_us, end_us);
        }
        let build_time = frame.build_time;
        let packet =
            capture_protocol_core::encode_frame_packet(&capture_protocol_core::FramePacket {
                sequence: frame.sequence,
                width: frame.width,
                height: frame.height,
                sensor_width: frame.sensor_width,
                sensor_height: frame.sensor_height,
                sensor_clock_us: frame.sensor_clock_us,
                pixels: &frame.pixels,
            })
            .map_err(|source| {
                ReplayError::Protocol(protocol::ReplayProtocolError::Protocol {
                    context: "preview frame",
                    source,
                })
            })?;
        ports.send_frame(packet).map_err(ReplayError::Output)?;
        self.emit_piezo(ports, frame.sensor_clock_us)?;
        self.emit_lvdt(ports, frame.sensor_clock_us)?;
        self.processing_ms = build_time.as_secs_f64() * 1_000.0;
        self.preview_runtime.clear_dirty();
        self.immediate = ImmediateFrame::NotRequested;
        self.next_frame_at = now.saturating_add(self.frame_interval);
        self.wake_counters.note_frame_emitted();
        self.request_diagnostics(ports, now, DiagnosticsPriority::Coalesced)
    }

    fn emit_piezo(
        &mut self,
        ports: &mut impl ReplayPort,
        sensor_clock_us: u64,
    ) -> Result<(), ReplayError> {
        if self.piezo.samples.is_empty() {
            return Ok(());
        }
        if self
            .piezo
            .last_frame_us
            .is_some_and(|last| sensor_clock_us < last.saturating_sub(1_000_000))
        {
            self.piezo.index = 0;
            self.piezo.first_sensor_us = None;
        }
        self.piezo.last_frame_us = Some(sensor_clock_us);
        let first_sensor_us = *self.piezo.first_sensor_us.get_or_insert(sensor_clock_us);
        let first_host_ns = self
            .piezo
            .samples
            .first()
            .map_or(0, |sample| sample.host_mono_ns);
        let due_host_ns = first_host_ns.saturating_add(
            sensor_clock_us
                .saturating_sub(first_sensor_us)
                .saturating_mul(1_000),
        );
        let mut batch: Vec<PiezoSample> = Vec::new();
        while batch.len() < MAX_PIEZO_BATCH_SAMPLES
            && let Some(sample) = self.piezo.samples.get(self.piezo.index)
        {
            if sample.host_mono_ns > due_host_ns {
                break;
            }
            batch.push(*sample);
            self.piezo.index += 1;
        }
        if batch.is_empty() {
            return Ok(());
        }
        let packet = capture_protocol_core::encode_piezo_batch(&native_stream_types::PiezoBatch {
            samples: batch,
        })
        .map_err(|source| {
            ReplayError::Protocol(protocol::ReplayProtocolError::Protocol {
                context: "piezo packet",
                source,
            })
        })?;
        ports.send_piezo(packet).map_err(ReplayError::Output)
    }

    fn emit_lvdt(
        &mut self,
        ports: &mut impl ReplayPort,
        sensor_clock_us: u64,
    ) -> Result<(), ReplayError> {
        let status = if self.lvdt.source_sample_count == 0 {
            ReplayLvdtStatus::Absent
        } else if self.lvdt.samples.is_empty() {
            ReplayLvdtStatus::Unanchored
        } else {
            ReplayLvdtStatus::Aligned
        };
        let navigation_generation = self.timeline.navigation_generation;
        let reset = !self.lvdt.emitted
            || self.lvdt.navigation_generation != Some(navigation_generation)
            || self
                .lvdt
                .last_cursor_us
                .is_some_and(|last| sensor_clock_us < last);
        let mut next_index = self.lvdt.next_index;
        let samples = if reset {
            self.lvdt.emitted = true;
            self.lvdt.navigation_generation = Some(navigation_generation);
            self.lvdt.last_cursor_us = Some(sensor_clock_us);
            if status == ReplayLvdtStatus::Aligned {
                let upper = self
                    .lvdt
                    .samples
                    .partition_point(|sample| sample.sensor_time_us <= sensor_clock_us);
                let lookback_start_us =
                    sensor_clock_us.saturating_sub(REPLAY_LVDT_RESET_LOOKBACK_US);
                let window_start = self
                    .lvdt
                    .samples
                    .partition_point(|sample| sample.sensor_time_us < lookback_start_us);
                let start = upper
                    .saturating_sub(MAX_REPLAY_LVDT_RESET_SAMPLES)
                    .max(window_start);
                next_index = upper;
                self.lvdt
                    .samples
                    .iter()
                    .skip(start)
                    .take(upper.saturating_sub(start))
                    .copied()
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            }
        } else if status == ReplayLvdtStatus::Aligned {
            let due_end = self
                .lvdt
                .samples
                .partition_point(|sample| sample.sensor_time_us <= sensor_clock_us);
            let start = self.lvdt.next_index.min(due_end);
            let take = due_end
                .saturating_sub(start)
                .min(MAX_REPLAY_LVDT_BATCH_SAMPLES);
            if take == 0 {
                self.lvdt.last_cursor_us = Some(sensor_clock_us);
                return Ok(());
            }
            next_index = start.saturating_add(take);
            self.lvdt.last_cursor_us = Some(sensor_clock_us);
            self.lvdt
                .samples
                .iter()
                .skip(start)
                .take(take)
                .copied()
                .collect::<Vec<_>>()
        } else {
            self.lvdt.last_cursor_us = Some(sensor_clock_us);
            return Ok(());
        };
        let channel = match status {
            ReplayLvdtStatus::Absent => None,
            ReplayLvdtStatus::Unanchored | ReplayLvdtStatus::Aligned => self.lvdt.channel,
        };
        let packet = capture_protocol_core::encode_replay_lvdt_batch(&ReplayLvdtBatch {
            generation: self.generation,
            channel,
            sequence: self.lvdt.sequence,
            reset,
            status,
            samples,
        })
        .map_err(|source| {
            ReplayError::Protocol(protocol::ReplayProtocolError::Protocol {
                context: "replay LVDT batch",
                source,
            })
        })?;
        ports.send_lvdt(packet).map_err(ReplayError::Output)?;
        self.lvdt.next_index = next_index;
        self.lvdt.sequence = self.lvdt.sequence.saturating_add(1);
        Ok(())
    }

    pub fn finish_loop(
        &mut self,
        ports: &mut impl ReplayPort,
        now: ReplayTime,
    ) -> Result<(), ReplayError> {
        if let Some(failure) = self.poll_index_failure(ports)?
            && self.last_error.is_none()
        {
            self.fail(
                ports,
                DiagnosticCategory::Acquisition,
                &format!("replay index failed: {failure}"),
            )?;
        }
        if self.last_error.is_none() {
            self.flush_diagnostics(ports, now)?;
        }
        Ok(())
    }
}
