use std::{
    path::PathBuf,
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};

use native_replay::NativeReplayReader;
use native_stream_types::{NativeBatch, PiezoSample};

use super::{
    arguments::frame_interval,
    filter_state::FilterState,
    output::OutputBus,
    preview::{PreviewRuntime, ReplayPreview},
    protocol::{
        self, CommandKind, ConfigurationOutcome, ConfigurationStatePacket, ControlMessage,
        DiagnosticCategory, DisplayConfigurationRequest, ReplayDiagnostics, VisualizationSettings,
    },
    rate_window::EventRateWindow,
    timeline::{
        FrameDisposition, ImmediateFrame, Playback, PositionReset, SourceState, TimelineState,
    },
    transport::ControlEvent,
    waits::{
        WaitOutcome, WaitPlan, WaitWake, WakeCounters, frame_due, preview_frame_pending,
        replay_wait_plan, wait_for_control,
    },
};

#[path = "worker/commands.rs"]
mod commands;

const DIAGNOSTICS_MIN_INTERVAL: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DiagnosticsPriority {
    Coalesced,
    Forced,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DiagnosticsTicket {
    forced: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingDiagnostics {
    forced: bool,
    due_at: Instant,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct DiagnosticsCounters {
    pub(super) requested: u64,
    pub(super) published: u64,
    pub(super) coalesced: u64,
    pub(super) forced: u64,
}

impl DiagnosticsCounters {
    pub(super) fn render(&self) -> String {
        format!(
            "diagnostics_requested={} diagnostics_published={} diagnostics_coalesced={} diagnostics_forced={}",
            self.requested, self.published, self.coalesced, self.forced
        )
    }
}

#[derive(Default)]
pub(super) struct DiagnosticsScheduler {
    pending: Option<PendingDiagnostics>,
    last_published: Option<Instant>,
    counters: DiagnosticsCounters,
}

impl DiagnosticsScheduler {
    fn open_at(&self, now: Instant) -> Instant {
        self.last_published.map_or(now, |previous| {
            previous
                .checked_add(DIAGNOSTICS_MIN_INTERVAL)
                .unwrap_or(now)
                .max(now)
        })
    }

    fn request(&mut self, now: Instant, priority: DiagnosticsPriority) {
        self.counters.requested = self.counters.requested.saturating_add(1);
        let forced = priority == DiagnosticsPriority::Forced;
        match &mut self.pending {
            Some(pending) => {
                self.counters.coalesced = self.counters.coalesced.saturating_add(1);
                if forced {
                    pending.forced = true;
                    pending.due_at = now;
                }
            }
            None => {
                self.pending = Some(PendingDiagnostics {
                    forced,
                    due_at: if forced { now } else { self.open_at(now) },
                });
            }
        }
    }

    fn take(&mut self, now: Instant) -> Option<DiagnosticsTicket> {
        let pending = self.pending?;
        if now < pending.due_at {
            return None;
        }
        self.pending = None;
        Some(DiagnosticsTicket {
            forced: pending.forced,
        })
    }

    fn complete(&mut self, now: Instant, ticket: DiagnosticsTicket) {
        self.counters.published = self.counters.published.saturating_add(1);
        if ticket.forced {
            self.counters.forced = self.counters.forced.saturating_add(1);
        }
        self.last_published = Some(now);
    }

    fn flush(&mut self, now: Instant) {
        if let Some(pending) = &mut self.pending {
            pending.due_at = now;
        }
    }

    fn pending_deadline(&self) -> Option<Instant> {
        self.pending.map(|pending| pending.due_at)
    }

    fn counters(&self) -> DiagnosticsCounters {
        self.counters
    }
}

pub(super) struct ReplaySource {
    pub(super) reader: NativeReplayReader,
    pub(super) source_path: PathBuf,
    pub(super) source_label: String,
    pub(super) generation: u64,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) start_us: u64,
    pub(super) end_us: u64,
}

pub(super) struct RenderState {
    pub(super) preview: ReplayPreview,
    pub(super) runtime: PreviewRuntime,
    pub(super) immediate: ImmediateFrame,
    pub(super) next_frame_at: Instant,
    pub(super) frame_interval: Duration,
    pub(super) target_fps: f64,
    pub(super) accumulation_ms: u32,
    pub(super) skipped_batches: u64,
    pub(super) processing_ms: f64,
    pub(super) visualization: VisualizationSettings,
    pub(super) last_configuration_request_id: u64,
}

pub(super) struct MetricsState {
    pub(super) total_events: u64,
    pub(super) positive_events: u64,
    pub(super) negative_events: u64,
    pub(super) total_triggers: u64,
    pub(super) rate_window: EventRateWindow,
    pub(super) diagnostic_sequence: u64,
    pub(super) batch: NativeBatch,
}

pub(super) struct PiezoState {
    pub(super) samples: Vec<PiezoSample>,
    pub(super) index: usize,
    pub(super) first_sensor_us: Option<u64>,
    pub(super) last_frame_us: Option<u64>,
}

pub(super) struct ExportState {
    active: Option<commands::ActiveExport>,
}

pub(super) struct Worker {
    pub(super) source: ReplaySource,
    pub(super) timeline: TimelineState,
    pub(super) render: RenderState,
    pub(super) metrics: MetricsState,
    pub(super) filters: FilterState,
    pub(super) export: ExportState,
    pub(super) piezo: PiezoState,
    pub(super) output: OutputBus,
    pub(super) last_error: Option<String>,
    pub(super) wake_counters: WakeCounters,
    diagnostics: DiagnosticsScheduler,
}

pub(super) struct WorkerInit {
    pub(super) reader: NativeReplayReader,
    pub(super) generation: u64,
    pub(super) source_path: PathBuf,
    pub(super) source_label: String,
    pub(super) start_us: u64,
    pub(super) end_us: u64,
    pub(super) playback_start_us: u64,
    pub(super) playback_end_us: u64,
    pub(super) selection: protocol::PlaybackSelection,
    pub(super) playback_loop: bool,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) preview: ReplayPreview,
    pub(super) visualization: VisualizationSettings,
    pub(super) preview_fps: f64,
    pub(super) accumulation_ms: u32,
    pub(super) output: OutputBus,
    pub(super) piezo_samples: Vec<PiezoSample>,
}

fn empty_batch() -> NativeBatch {
    NativeBatch {
        events: Vec::new(),
        triggers: Vec::new(),
        sensor_clock_us: 0,
        received_at: Instant::now(),
        health: None,
    }
}

impl Worker {
    pub(super) fn new(init: WorkerInit) -> Result<Self, String> {
        let filters = FilterState::new(init.width, init.height)?;
        Ok(Self {
            source: ReplaySource {
                reader: init.reader,
                source_path: init.source_path,
                source_label: init.source_label,
                generation: init.generation,
                width: init.width,
                height: init.height,
                start_us: init.start_us,
                end_us: init.end_us,
            },
            timeline: TimelineState {
                playback_start_us: init.playback_start_us,
                playback_end_us: init.playback_end_us,
                playback_loop: init.playback_loop,
                cursor_us: init.playback_start_us,
                delivered_endpoint_us: None,
                playback: Playback::Playing,
                rate: 1.0,
                pacing_anchor_us: init.playback_start_us,
                pacing_anchor_at: Instant::now(),
                source: SourceState::Active,
                navigation_generation: 0,
                selection: init.selection,
            },
            render: RenderState {
                preview: init.preview,
                runtime: PreviewRuntime::default(),
                immediate: ImmediateFrame::NotRequested,
                next_frame_at: Instant::now(),
                frame_interval: frame_interval(init.preview_fps),
                target_fps: init.preview_fps,
                accumulation_ms: init.accumulation_ms,
                skipped_batches: 0,
                processing_ms: 0.0,
                visualization: init.visualization,
                last_configuration_request_id: protocol::INITIAL_CONFIGURATION_REQUEST_ID,
            },
            metrics: MetricsState {
                total_events: 0,
                positive_events: 0,
                negative_events: 0,
                total_triggers: 0,
                rate_window: EventRateWindow::default(),
                diagnostic_sequence: 0,
                batch: empty_batch(),
            },
            filters,
            export: ExportState { active: None },
            piezo: PiezoState {
                samples: init.piezo_samples,
                index: 0,
                first_sensor_us: None,
                last_frame_us: None,
            },
            output: init.output,
            last_error: None,
            wake_counters: WakeCounters::default(),
            diagnostics: DiagnosticsScheduler::default(),
        })
    }

    pub(super) fn send_initial_messages(
        &mut self,
        device: Option<&protocol::DeviceInfo>,
        generation: u64,
    ) -> Result<(), String> {
        self.output
            .send_control(protocol::session_ready(device, 0)?)?;
        let snapshot = self.snapshot();
        self.output
            .send_control(protocol::replay_ready(generation, &snapshot)?)?;
        self.output
            .send_control(protocol::configuration_state_packet(
                &ConfigurationStatePacket {
                    session_generation: generation,
                    request_id: protocol::INITIAL_CONFIGURATION_REQUEST_ID,
                    outcome: ConfigurationOutcome::Initial,
                    visualization: self.render.visualization,
                    error: None,
                },
            )?)?;
        self.request_diagnostics(Instant::now(), DiagnosticsPriority::Forced)
    }

    pub(super) fn run(&mut self, controls: &Receiver<ControlEvent>) -> Result<(), String> {
        loop {
            self.publish_due_diagnostics(Instant::now())?;
            if self.timeline.should_loop_now() {
                if preview_frame_pending(&self.render.runtime) {
                    self.emit_frame()?;
                }
                let (start_us, _) = self.playback_range();
                self.loop_to(start_us)?;
            }
            self.poll_export()?;
            self.source.reader.poll_index();
            if let Some(failure) = self.source.reader.index_state().failure() {
                let message = format!("replay index failed: {failure}");
                self.fail(DiagnosticCategory::Acquisition, &message)?;
                break;
            }
            if let Some(error) = self.output.failed() {
                self.last_error = Some(error);
                break;
            }
            let mut stop = false;
            loop {
                match controls.try_recv() {
                    Ok(event) => match self.handle_event(event)? {
                        commands::EventAction::Continue => {}
                        commands::EventAction::Stop => {
                            stop = true;
                            break;
                        }
                    },
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        stop = true;
                        break;
                    }
                }
            }
            if stop {
                break;
            }
            if self.should_emit_frame() {
                self.emit_frame()?;
            }
            let should_read = self.timeline.source != SourceState::Exhausted
                && (self.timeline.playback.is_playing()
                    || self.render.immediate == ImmediateFrame::Requested);
            if should_read {
                match self.source.reader.read_batch_into(&mut self.metrics.batch) {
                    Ok(true) => {
                        let (playback_start_us, playback_end_us) = self.active_playback_bounds();
                        if self.timeline.playback_loop
                            && self.metrics.batch.sensor_clock_us < playback_start_us
                        {
                            continue;
                        }
                        let endpoint_us = self.metrics.batch.sensor_clock_us.min(playback_end_us);
                        let navigation_before = self.timeline.navigation_generation;
                        let outcome = loop {
                            match self.wait_for_pacing(endpoint_us, controls)? {
                                WaitOutcome::FrameDue => self.emit_frame()?,
                                outcome => break outcome,
                            }
                        };
                        match outcome {
                            WaitOutcome::Ready => {
                                if navigation_before == self.timeline.navigation_generation {
                                    self.accept_batch()?;
                                }
                            }
                            WaitOutcome::Interrupted => {}
                            WaitOutcome::Stop => break,
                            WaitOutcome::FrameDue => {}
                        }
                    }
                    Ok(false) => {
                        if let Err(error) = self.source.reader.index_now() {
                            let message = format!("replay index failed: {error}");
                            self.fail(DiagnosticCategory::Acquisition, &message)?;
                            break;
                        }
                        self.timeline.source = SourceState::Exhausted;
                        self.request_diagnostics(Instant::now(), DiagnosticsPriority::Forced)?;
                    }
                    Err(error) => {
                        let message = format!("replay read failed: {error}");
                        self.fail(DiagnosticCategory::Acquisition, &message)?;
                        break;
                    }
                }
            }
            if self.render.immediate == ImmediateFrame::Requested
                && !self.render.runtime.has_data()
                && (self.render.runtime.is_paused()
                    || self.timeline.source == SourceState::Exhausted)
            {
                self.render.immediate = ImmediateFrame::NotRequested;
            }
            if self.timeline.playback_loop
                && self.timeline.playback.is_playing()
                && self.timeline.cursor_us >= self.playback_range().1
            {
                self.timeline.source = SourceState::Exhausted;
            }
            let plan = self.wait_plan(Instant::now());
            if plan == WaitPlan::Immediate {
                self.wake_counters.immediate_rounds =
                    self.wake_counters.immediate_rounds.saturating_add(1);
                continue;
            }
            match wait_for_control(controls, plan, &mut self.wake_counters) {
                WaitWake::Control(event) => match self.handle_event(*event)? {
                    commands::EventAction::Continue => {}
                    commands::EventAction::Stop => break,
                },
                WaitWake::Deadline => {}
                WaitWake::Disconnected => break,
            }
        }
        self.source.reader.poll_index();
        if let Some(failure) = self.source.reader.index_state().failure()
            && self.last_error.is_none()
        {
            let message = format!("replay index failed: {failure}");
            self.fail(DiagnosticCategory::Acquisition, &message)?;
        }
        if self.last_error.is_none() {
            self.flush_diagnostics(Instant::now())?;
        }
        Ok(())
    }

    fn wait_for_pacing(
        &mut self,
        endpoint_us: u64,
        controls: &Receiver<ControlEvent>,
    ) -> Result<WaitOutcome, String> {
        if !self.timeline.playback.is_playing() {
            return Ok(WaitOutcome::Ready);
        }
        let navigation_before = self.timeline.navigation_generation;
        loop {
            self.publish_due_diagnostics(Instant::now())?;
            let now = Instant::now();
            let pacing_deadline = self.timeline.pacing_deadline(endpoint_us);
            if now >= pacing_deadline || !self.timeline.playback.is_playing() {
                return Ok(WaitOutcome::Ready);
            }
            if self.should_emit_frame_at(now) {
                return Ok(WaitOutcome::FrameDue);
            }
            let deadline = self.pacing_wait_deadline(pacing_deadline);
            let plan = WaitPlan::from_deadline(deadline, now);
            match wait_for_control(controls, plan, &mut self.wake_counters) {
                WaitWake::Control(event) => {
                    if self.handle_event(*event)? == commands::EventAction::Stop {
                        return Ok(WaitOutcome::Stop);
                    }
                    if navigation_before != self.timeline.navigation_generation {
                        return Ok(WaitOutcome::Interrupted);
                    }
                }
                WaitWake::Deadline => {}
                WaitWake::Disconnected => return Ok(WaitOutcome::Stop),
            }
        }
    }

    fn pacing_wait_deadline(&self, pacing_deadline: Instant) -> Instant {
        let deadline = if preview_frame_pending(&self.render.runtime) {
            self.render.next_frame_at.min(pacing_deadline)
        } else {
            pacing_deadline
        };
        self.diagnostics
            .pending_deadline()
            .map_or(deadline, |pending| deadline.min(pending))
    }

    fn wait_plan(&self, now: Instant) -> WaitPlan {
        let plan = replay_wait_plan(
            self.render.immediate,
            self.timeline.playback,
            self.timeline.playback_loop,
            self.timeline.source,
            &self.render.runtime,
            self.render.next_frame_at,
            now,
        );
        if plan == WaitPlan::Immediate {
            return WaitPlan::Immediate;
        }
        match (plan, self.diagnostics.pending_deadline()) {
            (plan, None) => plan,
            (WaitPlan::Until(existing), Some(pending)) => {
                WaitPlan::from_deadline(existing.min(pending), now)
            }
            (WaitPlan::Idle, Some(pending)) => WaitPlan::from_deadline(pending, now),
            (WaitPlan::Immediate, Some(_)) => WaitPlan::Immediate,
        }
    }

    fn should_emit_frame(&self) -> bool {
        self.should_emit_frame_at(Instant::now())
    }

    fn should_emit_frame_at(&self, now: Instant) -> bool {
        frame_due(
            &self.render.runtime,
            self.render.immediate,
            self.render.next_frame_at,
            now,
        )
    }

    pub(super) fn active_playback_bounds(&self) -> (u64, u64) {
        if self.timeline.playback_loop {
            self.playback_range()
        } else {
            (
                self.timeline.playback_start_us,
                self.timeline.playback_end_us,
            )
        }
    }

    pub(super) fn playback_range(&self) -> (u64, u64) {
        self.timeline
            .playback_range(self.source.start_us, self.source.end_us)
    }

    fn accept_batch(&mut self) -> Result<(), String> {
        let (playback_start_us, playback_end_us) = self.active_playback_bounds();
        if self.timeline.playback_loop {
            self.metrics
                .batch
                .events
                .retain(|event| event.t_us >= playback_start_us && event.t_us <= playback_end_us);
            self.metrics.batch.triggers.retain(|trigger| {
                trigger.t_us >= playback_start_us && trigger.t_us <= playback_end_us
            });
            self.metrics.batch.sensor_clock_us = self
                .metrics
                .batch
                .sensor_clock_us
                .clamp(playback_start_us, playback_end_us);
        } else if self.metrics.batch.sensor_clock_us > playback_end_us {
            self.metrics
                .batch
                .events
                .retain(|event| event.t_us <= playback_end_us);
            self.metrics
                .batch
                .triggers
                .retain(|trigger| trigger.t_us <= playback_end_us);
            self.metrics.batch.sensor_clock_us = playback_end_us;
        }
        self.filters
            .apply(&mut self.metrics.batch.events, self.source.generation)?;
        let clock_us = self.metrics.batch.sensor_clock_us;
        let event_count = self.metrics.batch.events.len() as u64;
        let mut positive = 0u64;
        let mut newest_event_us = None;
        for event in &self.metrics.batch.events {
            if event.on {
                positive = positive.saturating_add(1);
            }
            newest_event_us =
                Some(newest_event_us.map_or(event.t_us, |current: u64| current.max(event.t_us)));
            self.metrics.rate_window.observe_event(event.t_us, event.on);
        }
        let negative = event_count.saturating_sub(positive);
        self.metrics.total_events = self.metrics.total_events.saturating_add(event_count);
        self.metrics.total_triggers = self
            .metrics
            .total_triggers
            .saturating_add(self.metrics.batch.triggers.len() as u64);
        self.metrics.positive_events = self.metrics.positive_events.saturating_add(positive);
        self.metrics.negative_events = self.metrics.negative_events.saturating_add(negative);
        let latest_sensor_clock_us =
            newest_event_us.map_or(clock_us, |newest| clock_us.max(newest));
        self.metrics.rate_window.advance_to(latest_sensor_clock_us);
        if self.render.runtime.is_paused() {
            self.render.skipped_batches = self.render.skipped_batches.saturating_add(1);
        } else {
            self.render
                .preview
                .update(&self.metrics.batch)
                .map_err(|error| format!("preview update failed: {error}"))?;
            self.render.runtime.set_data(true);
            self.render.runtime.mark_dirty();
        }
        self.timeline.delivered_endpoint_us = Some(clock_us);
        if self.timeline.playback.is_playing() {
            self.timeline.cursor_us = clock_us;
        }
        Ok(())
    }

    fn emit_frame(&mut self) -> Result<(), String> {
        if !self.render.runtime.has_data() {
            self.render.immediate = ImmediateFrame::NotRequested;
            return Ok(());
        }
        let started = Instant::now();
        let mut frame = self
            .render
            .preview
            .frame()
            .map_err(|error| format!("preview frame failed: {error}"))?;
        if self.render.immediate == ImmediateFrame::Requested
            || frame.sensor_clock_us < self.source.start_us
            || frame.sensor_clock_us > self.source.end_us
        {
            frame.sensor_clock_us = self.timeline.cursor_us;
        }
        if self.timeline.playback_loop {
            let (start_us, end_us) = self.playback_range();
            frame.sensor_clock_us = frame.sensor_clock_us.clamp(start_us, end_us);
        }
        let packet = protocol::frame_packet(&frame)?;
        self.output.send_frame(packet)?;
        self.emit_piezo(frame.sensor_clock_us)?;
        self.render.processing_ms = started.elapsed().as_secs_f64() * 1_000.0;
        self.render.runtime.clear_dirty();
        self.render.immediate = ImmediateFrame::NotRequested;
        self.render.next_frame_at = started + self.render.frame_interval;
        self.wake_counters.frames_emitted = self.wake_counters.frames_emitted.saturating_add(1);
        self.request_diagnostics(Instant::now(), DiagnosticsPriority::Coalesced)
    }

    fn emit_piezo(&mut self, sensor_clock_us: u64) -> Result<(), String> {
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
        while self.piezo.index < self.piezo.samples.len()
            && self.piezo.samples[self.piezo.index].host_mono_ns <= due_host_ns
            && batch.len() < 1024
        {
            batch.push(self.piezo.samples[self.piezo.index]);
            self.piezo.index += 1;
        }
        if batch.is_empty() {
            return Ok(());
        }
        let packet = capture_protocol_core::encode_piezo_batch(&native_stream_types::PiezoBatch {
            samples: batch,
        })
        .map_err(|error| format!("piezo packet failed: {error}"))?;
        self.output.send_piezo(packet)
    }

    fn handle_event(&mut self, event: ControlEvent) -> Result<commands::EventAction, String> {
        match event {
            ControlEvent::Eof => Ok(commands::EventAction::Stop),
            ControlEvent::OutputFailed(message) => {
                self.last_error = Some(message);
                Ok(commands::EventAction::Stop)
            }
            ControlEvent::ExportFinished(_) => Ok(commands::EventAction::Continue),
            ControlEvent::Error(error) => {
                self.send_error(error.category, &error.message)?;
                if error.fatal {
                    self.last_error = Some(error.message);
                    Ok(commands::EventAction::Stop)
                } else {
                    Ok(commands::EventAction::Continue)
                }
            }
            ControlEvent::Message(ControlMessage::Command(command)) => match command.kind {
                CommandKind::StartRecording => {
                    self.send_error(
                        DiagnosticCategory::Recording,
                        "recording is unavailable during replay",
                    )?;
                    Ok(commands::EventAction::Continue)
                }
                CommandKind::StopRecording => Ok(commands::EventAction::Continue),
                CommandKind::PausePreview => {
                    self.render.runtime.pause();
                    self.render.immediate = ImmediateFrame::NotRequested;
                    self.request_diagnostics(Instant::now(), DiagnosticsPriority::Forced)?;
                    Ok(commands::EventAction::Continue)
                }
                CommandKind::ResumePreview => {
                    self.render.runtime.resume();
                    self.render.immediate = ImmediateFrame::Requested;
                    self.request_diagnostics(Instant::now(), DiagnosticsPriority::Forced)?;
                    Ok(commands::EventAction::Continue)
                }
                CommandKind::Shutdown => Ok(commands::EventAction::Stop),
                CommandKind::EnableRerun | CommandKind::DisableRerun => {
                    self.send_error(
                        DiagnosticCategory::Visualization,
                        "Rerun controls are not implemented in the native replay worker",
                    )?;
                    Ok(commands::EventAction::Continue)
                }
                CommandKind::StartHotPixelBaseline | CommandKind::StopHotPixelBaseline => {
                    self.send_error(
                        DiagnosticCategory::HotPixel,
                        "hot-pixel baselines require a live camera source",
                    )?;
                    Ok(commands::EventAction::Continue)
                }
                CommandKind::ReconnectPiezo => {
                    self.send_error(
                        DiagnosticCategory::PiezoReconnect,
                        "piezo reconnect requires a live camera source",
                    )?;
                    Ok(commands::EventAction::Continue)
                }
            },
            ControlEvent::Message(ControlMessage::Configuration(request)) => {
                self.handle_configuration(request)?;
                Ok(commands::EventAction::Continue)
            }
            ControlEvent::Message(ControlMessage::Replay(command)) => {
                self.handle_replay(command)?;
                Ok(commands::EventAction::Continue)
            }
            ControlEvent::Message(ControlMessage::ExportCancel {
                generation,
                request_id,
            }) => {
                if generation == self.source.generation
                    && let Some(active) = self.export.active.as_ref()
                    && active.request_id == request_id
                {
                    active
                        .cancel
                        .store(true, std::sync::atomic::Ordering::Release);
                }
                Ok(commands::EventAction::Continue)
            }
        }
    }

    fn handle_configuration(&mut self, request: DisplayConfigurationRequest) -> Result<(), String> {
        if request.session_generation != self.source.generation {
            self.send_error(
                DiagnosticCategory::Configuration,
                "configuration session generation is stale",
            )?;
            return Ok(());
        }
        if request.request_id <= self.render.last_configuration_request_id {
            self.send_error(
                DiagnosticCategory::Configuration,
                "configuration request id is stale",
            )?;
            return Ok(());
        }
        if !request.runtime_state_unchanged {
            self.render.last_configuration_request_id = request.request_id;
            self.send_configuration(
                request.request_id,
                ConfigurationOutcome::Rejected,
                self.render.visualization,
                Some("display-only request cannot change sensor, transport, or recording state"),
            )?;
            return Ok(());
        }
        if request.visualization == self.render.visualization {
            self.render.last_configuration_request_id = request.request_id;
            self.send_configuration(
                request.request_id,
                ConfigurationOutcome::Rejected,
                self.render.visualization,
                Some("sensor configuration is unavailable for replay"),
            )?;
            return Ok(());
        }
        if !(1..=native_preview::MAX_ACCUMULATION_MS)
            .contains(&request.visualization.accumulation_ms)
        {
            self.render.last_configuration_request_id = request.request_id;
            self.send_configuration(
                request.request_id,
                ConfigurationOutcome::Rejected,
                self.render.visualization,
                Some("display accumulation is outside preview bounds"),
            )?;
            return Ok(());
        }
        if let Err(error) = self
            .render
            .preview
            .set_accumulation_ms(request.visualization.accumulation_ms)
        {
            return Err(format!("replay preview settings failed: {error}"));
        }
        self.render.last_configuration_request_id = request.request_id;
        self.render.visualization = request.visualization;
        self.render.accumulation_ms = request.visualization.accumulation_ms;
        self.render.target_fps = f64::from(request.visualization.target_fps);
        self.render.frame_interval = frame_interval(self.render.target_fps);
        self.render.next_frame_at = Instant::now();
        self.render.immediate = ImmediateFrame::Requested;
        self.send_configuration(
            request.request_id,
            ConfigurationOutcome::Applied,
            self.render.visualization,
            None,
        )?;
        self.request_diagnostics(Instant::now(), DiagnosticsPriority::Forced)
    }

    fn preview_reset_failure(error: native_preview::PreviewError) -> String {
        format!("replay preview reset failed: {error}")
    }

    pub(super) fn validate_position_reset(&self) -> Result<(), String> {
        self.render
            .preview
            .validate_reset()
            .map_err(Self::preview_reset_failure)
    }

    pub(super) fn reset_to_position(&mut self, reset: PositionReset) -> Result<(), String> {
        self.validate_position_reset()?;
        self.render
            .preview
            .reset()
            .map_err(Self::preview_reset_failure)?;
        self.filters.reset_temporal();
        self.render.runtime.set_data(false);
        if reset.output_frame == FrameDisposition::Discard {
            self.output.discard_frame();
        }
        self.timeline.cursor_us = reset.cursor_us;
        self.timeline.delivered_endpoint_us = Some(reset.delivered_endpoint_us);
        self.timeline.source = SourceState::Active;
        self.render.immediate = reset.immediate;
        self.timeline.navigation_generation = self.timeline.navigation_generation.saturating_add(1);
        self.metrics.rate_window.reset();
        self.timeline.reset_pacing();
        Ok(())
    }

    fn send_configuration(
        &self,
        request_id: u64,
        outcome: ConfigurationOutcome,
        visualization: VisualizationSettings,
        error: Option<&'static str>,
    ) -> Result<(), String> {
        self.output
            .send_control(protocol::configuration_state_packet(
                &ConfigurationStatePacket {
                    session_generation: self.source.generation,
                    request_id,
                    outcome,
                    visualization,
                    error,
                },
            )?)
    }

    pub(super) fn request_diagnostics(
        &mut self,
        now: Instant,
        priority: DiagnosticsPriority,
    ) -> Result<(), String> {
        self.diagnostics.request(now, priority);
        self.publish_due_diagnostics(now)
    }

    fn publish_due_diagnostics(&mut self, now: Instant) -> Result<(), String> {
        let Some(ticket) = self.diagnostics.take(now) else {
            return Ok(());
        };
        self.send_diagnostics()?;
        self.diagnostics.complete(now, ticket);
        Ok(())
    }

    fn flush_diagnostics(&mut self, now: Instant) -> Result<(), String> {
        self.diagnostics.flush(now);
        self.publish_due_diagnostics(now)
    }

    fn send_diagnostics(&mut self) -> Result<(), String> {
        let stats = self.render.preview.stats();
        let rates = self.metrics.rate_window.rates();
        self.metrics.diagnostic_sequence = self.metrics.diagnostic_sequence.saturating_add(1);
        let packet = protocol::diagnostics_packet(&ReplayDiagnostics {
            session_generation: self.source.generation,
            diagnostic_sequence: self.metrics.diagnostic_sequence,
            sensor_clock_us: stats.sensor_clock_us.unwrap_or(self.timeline.cursor_us),
            total_events: self.metrics.total_events,
            positive_events: self.metrics.positive_events,
            negative_events: self.metrics.negative_events,
            total_rate_hz: rates.total_hz,
            positive_rate_hz: rates.positive_hz,
            negative_rate_hz: rates.negative_hz,
            preview_sequence: stats.frames_built,
            preview_fps: self.render.target_fps,
            accumulation_ms: self.render.accumulation_ms,
            preview_paused: self.render.runtime.is_paused(),
            skipped_batches: self.render.skipped_batches,
            processing_ms: self.render.processing_ms,
            representative_window: super::rate_window::representative_window_report(
                &self.metrics.rate_window,
            ),
        })?;
        self.output.send_control(packet)
    }

    fn send_error(&mut self, category: DiagnosticCategory, message: &str) -> Result<(), String> {
        self.output
            .send_control(protocol::session_error(category, message)?)
    }

    fn fail(&mut self, category: DiagnosticCategory, message: &str) -> Result<(), String> {
        self.last_error = Some(message.to_owned());
        self.send_error(category, message)
    }

    pub(super) fn peak_retained_bytes(&self) -> usize {
        self.source.reader.peak_retained_bytes()
    }

    pub(super) fn preview_retained_bytes(&self) -> usize {
        self.render.preview.retained_bytes()
    }

    pub(super) fn dropped_frames(&self) -> u64 {
        self.output.dropped_frames()
    }

    pub(super) fn wake_summary(&self) -> String {
        self.wake_counters.render()
    }

    pub(super) fn diagnostics_summary(&self) -> String {
        self.diagnostics.counters().render()
    }

    pub(super) fn total_events(&self) -> u64 {
        self.metrics.total_events
    }

    pub(super) fn last_error(&self) -> Option<String> {
        self.last_error.clone()
    }

    pub(super) fn seek_initial(&mut self, target_us: u64) -> Result<(), String> {
        self.source
            .reader
            .seek(target_us)
            .map(|_| ())
            .map_err(|error| format!("replay seek to playback start failed: {error}"))
    }

    pub(super) fn send_final(&self, packet: Vec<u8>) -> Result<(), String> {
        self.output.send_control(packet)
    }

    pub(super) fn close_output(&self) {
        self.output.close();
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io,
        path::PathBuf,
        sync::mpsc::{Receiver, sync_channel},
        thread::JoinHandle,
        time::Duration,
    };

    use native_replay::fixture::{FixtureConfig, write_fixture};

    use super::*;
    use crate::{
        preview::{PreviewFault, new_preview},
        protocol::{
            DisplayConfigurationRequest, PlaybackSelection, ReplayCommand, ReplayOperation,
            VisualizationSettings,
        },
        transport::ControlEvent,
    };

    fn write_fixture_file(directory: &tempfile::TempDir, name: &str) -> PathBuf {
        let path = directory.path().join(name);
        write_fixture(
            &path,
            &FixtureConfig {
                events: 2_000,
                events_per_message: 500,
                trigger_interval_us: 5_000,
                start_us: 0,
                width: 64,
                height: 48,
                chunk_size_bytes: 16 * 1024,
                indexed: true,
                message_indexes: true,
                device_attachment: None,
            },
        )
        .expect("fixture");
        std::fs::canonicalize(&path).expect("canonical fixture")
    }

    struct TestWorker {
        directory: tempfile::TempDir,
        source_path: PathBuf,
        worker: Worker,
        output_thread: Option<JoinHandle<()>>,
        _wake: Receiver<ControlEvent>,
    }

    impl TestWorker {
        fn new(fault: PreviewFault) -> Self {
            let directory = tempfile::tempdir().expect("tempdir");
            let source_path = write_fixture_file(&directory, "source.mcap");
            let reader = NativeReplayReader::open(&source_path).expect("open fixture");
            let info = reader.info().clone();
            let preview = new_preview(&info, 50).expect("preview").with_fault(fault);
            let (wake, wake_receiver) = sync_channel(16);
            let (output, output_thread) =
                OutputBus::start_with(wake, io::sink()).expect("output bus");
            let source_label = source_path.to_string_lossy().into_owned();
            let worker = Worker::new(WorkerInit {
                reader,
                generation: 1,
                source_path: source_path.clone(),
                source_label,
                start_us: info.sensor_start_us,
                end_us: info.sensor_end_us,
                playback_start_us: info.sensor_start_us,
                playback_end_us: info.sensor_end_us,
                selection: PlaybackSelection::Empty,
                playback_loop: false,
                width: info.geometry.width(),
                height: info.geometry.height(),
                preview,
                visualization: VisualizationSettings::default(),
                preview_fps: 120.0,
                accumulation_ms: 50,
                output,
                piezo_samples: Vec::new(),
            })
            .expect("worker");
            Self {
                directory,
                source_path,
                worker,
                output_thread: Some(output_thread),
                _wake: wake_receiver,
            }
        }

        fn command(&self, request_id: u64, operation: ReplayOperation) -> ReplayCommand {
            ReplayCommand {
                generation: 1,
                request_id,
                source_generation: 1,
                input_path: Some(self.source_path.to_string_lossy().into_owned()),
                operation,
            }
        }

        fn first_event_us(&mut self) -> u64 {
            let mut batch = empty_batch();
            assert!(
                self.worker
                    .source
                    .reader
                    .read_batch_into(&mut batch)
                    .expect("read fixture")
            );
            batch.events.first().expect("fixture event").t_us
        }
    }

    impl Drop for TestWorker {
        fn drop(&mut self) {
            self.worker.close_output();
            if let Some(handle) = self.output_thread.take() {
                let _ = handle.join();
            }
        }
    }

    fn assert_preview_reset_failure(error: &str) {
        assert!(
            error.starts_with("replay preview reset failed:"),
            "unexpected failure: {error}"
        );
    }

    #[test]
    fn preview_reset_failure_leaves_seek_reader_timeline_and_filters_unchanged() {
        let mut test = TestWorker::new(PreviewFault::Reset);
        let cursor_before = test.worker.timeline.cursor_us;
        let delivered_before = test.worker.timeline.delivered_endpoint_us;
        let navigation_before = test.worker.timeline.navigation_generation;
        let command = test.command(
            1,
            ReplayOperation::Seek {
                sensor_time_us: 500,
            },
        );
        let error = test
            .worker
            .handle_replay(command)
            .expect_err("preview reset failure must terminate");
        assert_preview_reset_failure(&error);
        assert_eq!(test.worker.timeline.cursor_us, cursor_before);
        assert_eq!(test.worker.timeline.delivered_endpoint_us, delivered_before);
        assert_eq!(
            test.worker.timeline.navigation_generation,
            navigation_before
        );
        assert!(test.worker.filters.filters().is_empty());
        assert_eq!(test.first_event_us(), 0);
    }

    #[test]
    fn preview_reset_failure_leaves_filter_relocation_and_loop_state_unchanged() {
        let mut filter_test = TestWorker::new(PreviewFault::Reset);
        let filter_command = filter_test.command(
            1,
            ReplayOperation::SetFilters {
                filters: vec![event_filters::FilterSpec::Polarity {
                    include_on: true,
                    include_off: false,
                }],
                preserve_original_events: true,
            },
        );
        let error = filter_test
            .worker
            .handle_replay(filter_command)
            .expect_err("filter reset failure must terminate");
        assert_preview_reset_failure(&error);
        assert!(filter_test.worker.filters.filters().is_empty());
        assert!(!filter_test.worker.filters.filters_bypassed());
        assert_eq!(filter_test.first_event_us(), 0);

        let mut relocate_test = TestWorker::new(PreviewFault::Reset);
        let relocated_path = write_fixture_file(&relocate_test.directory, "relocated.mcap");
        let source_path_before = relocate_test.worker.source.source_path.clone();
        let source_label_before = relocate_test.worker.source.source_label.clone();
        let relocate_command = ReplayCommand {
            generation: 1,
            request_id: 2,
            source_generation: 1,
            input_path: Some(relocated_path.to_string_lossy().into_owned()),
            operation: ReplayOperation::RelocateSource,
        };
        let error = relocate_test
            .worker
            .handle_replay(relocate_command)
            .expect_err("relocation reset failure must terminate");
        assert_preview_reset_failure(&error);
        assert_eq!(relocate_test.worker.source.source_path, source_path_before);
        assert_eq!(
            relocate_test.worker.source.source_label,
            source_label_before
        );
        assert_eq!(relocate_test.first_event_us(), 0);

        let mut loop_test = TestWorker::new(PreviewFault::Reset);
        let cursor_before = loop_test.worker.timeline.cursor_us;
        let error = loop_test
            .worker
            .loop_to(500)
            .expect_err("loop reset failure must terminate");
        assert_preview_reset_failure(&error);
        assert_eq!(loop_test.worker.timeline.cursor_us, cursor_before);
        assert_eq!(loop_test.first_event_us(), 0);
    }

    #[test]
    fn preview_settings_failure_leaves_visualization_and_preview_settings_unchanged() {
        let mut test = TestWorker::new(PreviewFault::Settings);
        let visualization_before = test.worker.render.visualization;
        let accumulation_before = test.worker.render.accumulation_ms;
        let target_fps_before = test.worker.render.target_fps;
        let frame_interval_before = test.worker.render.frame_interval;
        let configuration_request_before = test.worker.render.last_configuration_request_id;
        let request = DisplayConfigurationRequest {
            session_generation: 1,
            request_id: 2,
            acknowledged_request_id: 0,
            visualization: VisualizationSettings {
                target_fps: 60,
                accumulation_ms: 80,
                ..VisualizationSettings::default()
            },
            runtime_state_unchanged: true,
        };
        let error = test
            .worker
            .handle_configuration(request)
            .expect_err("preview settings failure must terminate");
        assert!(
            error.starts_with("replay preview settings failed:"),
            "unexpected failure: {error}"
        );
        assert_eq!(test.worker.render.visualization, visualization_before);
        assert_eq!(test.worker.render.accumulation_ms, accumulation_before);
        assert_eq!(test.worker.render.target_fps, target_fps_before);
        assert_eq!(test.worker.render.frame_interval, frame_interval_before);
        assert_eq!(
            test.worker.render.last_configuration_request_id,
            configuration_request_before
        );
        assert_eq!(test.worker.render.preview.stats().accumulation_ms, 50);
    }

    #[test]
    fn diagnostics_scheduler_coalesces_high_rate_frame_requests() {
        let start = Instant::now();
        let mut scheduler = DiagnosticsScheduler::default();
        let mut published = 0_u64;
        for frame in 0..600_u64 {
            let clock = start + Duration::from_micros(frame * 4_166);
            scheduler.request(clock, DiagnosticsPriority::Coalesced);
            while let Some(ticket) = scheduler.take(clock) {
                scheduler.complete(clock, ticket);
                published += 1;
            }
        }
        let counters = scheduler.counters();
        assert_eq!(counters.requested, 600);
        assert_eq!(counters.published, published);
        assert_eq!(counters.forced, 0);
        let uncoalesced = published + u64::from(scheduler.pending_deadline().is_some());
        assert_eq!(counters.coalesced, 600 - uncoalesced);
        assert!((15..=20).contains(&published), "{published}");
        assert!(counters.coalesced > 570);
    }

    #[test]
    fn diagnostics_scheduler_defers_coalesced_requests_and_publishes_forced_changes() {
        let start = Instant::now();
        let mut scheduler = DiagnosticsScheduler::default();
        scheduler.request(start, DiagnosticsPriority::Forced);
        let initial = scheduler.take(start).expect("initial diagnostics");
        assert!(initial.forced);
        scheduler.complete(start, initial);
        let early = start + Duration::from_millis(10);
        scheduler.request(early, DiagnosticsPriority::Coalesced);
        assert!(scheduler.take(early).is_none());
        assert_eq!(
            scheduler.pending_deadline(),
            Some(start + DIAGNOSTICS_MIN_INTERVAL)
        );
        let forced_at = start + Duration::from_millis(20);
        scheduler.request(forced_at, DiagnosticsPriority::Forced);
        assert_eq!(scheduler.pending_deadline(), Some(forced_at));
        let forced = scheduler.take(forced_at).expect("forced diagnostics");
        assert!(forced.forced);
        scheduler.complete(forced_at, forced);
        assert!(scheduler.take(forced_at).is_none());
        let coalesced_at = start + Duration::from_millis(30);
        scheduler.request(coalesced_at, DiagnosticsPriority::Coalesced);
        let flush_at = start + Duration::from_millis(40);
        scheduler.flush(flush_at);
        let flushed = scheduler.take(flush_at).expect("flushed diagnostics");
        assert!(!flushed.forced);
        scheduler.complete(flush_at, flushed);
        let counters = scheduler.counters();
        assert_eq!(counters.requested, 4);
        assert_eq!(counters.published, 3);
        assert_eq!(counters.forced, 2);
        assert_eq!(counters.coalesced, 1);
    }

    #[test]
    fn frame_emission_coalesces_diagnostics_and_flush_publishes_final_state() {
        let mut test = TestWorker::new(PreviewFault::Reset);
        test.worker
            .send_initial_messages(None, 1)
            .expect("initial messages");
        let initial = test.worker.diagnostics.counters();
        assert_eq!(initial.requested, 1);
        assert_eq!(initial.published, 1);
        assert_eq!(initial.forced, 1);
        let mut batch = empty_batch();
        assert!(
            test.worker
                .source
                .reader
                .read_batch_into(&mut batch)
                .expect("read fixture")
        );
        test.worker.metrics.batch = batch;
        test.worker.accept_batch().expect("accept batch");
        for _ in 0..200 {
            test.worker.emit_frame().expect("emit frame");
        }
        let during = test.worker.diagnostics.counters();
        assert_eq!(during.requested, 201);
        assert!(during.coalesced >= 190, "{during:?}");
        assert!(during.published <= 3, "{during:?}");
        test.worker
            .flush_diagnostics(Instant::now())
            .expect("flush diagnostics");
        let after = test.worker.diagnostics.counters();
        assert!(after.published > initial.published);
        assert!(after.published <= during.published + 1);
    }
}
