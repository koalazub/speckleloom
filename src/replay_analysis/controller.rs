use super::clip::{
    ClipExportMode, ClipExportProgress, ClipExportReceipt, clip_filter_specs, clip_output_path,
    receipt_matches_export, validate_clip_export_request,
};
use super::filter::{ReplayFilterChain, ReplayFilterField, ReplayFilterKind};
use super::model::{
    PlaybackIntent, REQUEST_CANCEL_DEADLINE, REQUEST_DISPATCH_DEADLINE, REQUEST_RESULT_DEADLINE,
    ReplayAnalysisOutcome, ReplayAnalysisProgressEvent, ReplayAnalysisRequest,
    ReplayAnalysisResult, ReplayAnalysisSnapshot, ReplayControllerError, ReplayExportCancelRequest,
    ReplayHostContext, ReplayOperation, ReplayParameterError, ReplayRangeError, ReplayRequestId,
    ReplaySessionGeneration, ReplaySnapshotError, ReplayTransportGate, validate_playback_rate,
};
use super::timeline::{PlaybackCursorClock, SensorTimeRange, format_duration_us};
use crate::capture_protocol::Source;
use crate::ui_design::{self, CountUnit, DurationInput};
use std::{
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

pub(super) trait ReplayClock: std::fmt::Debug {
    fn now(&self) -> Instant;
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct SystemClock;

impl ReplayClock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ExportCancelState {
    Outbound(ReplayExportCancelRequest),
    Sent { deadline: Instant },
}

#[derive(Clone, Debug)]
pub(super) struct InFlightRequest {
    request: ReplayAnalysisRequest,
    deadline: Instant,
}

#[derive(Clone, Debug)]
pub(super) struct ExportInFlight {
    inflight: InFlightRequest,
    cancel: Option<ExportCancelState>,
}

#[derive(Clone, Debug)]
pub(super) enum AwaitingRequest {
    Operation(InFlightRequest),
    Export(ExportInFlight),
}

impl AwaitingRequest {
    fn new(inflight: InFlightRequest) -> Self {
        if inflight.request.operation.is_export() {
            Self::Export(ExportInFlight {
                inflight,
                cancel: None,
            })
        } else {
            Self::Operation(inflight)
        }
    }

    fn inflight(&self) -> &InFlightRequest {
        match self {
            Self::Operation(inflight) => inflight,
            Self::Export(export) => &export.inflight,
        }
    }

    fn inflight_mut(&mut self) -> &mut InFlightRequest {
        match self {
            Self::Operation(inflight) => inflight,
            Self::Export(export) => &mut export.inflight,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) enum ReplayRequestState {
    #[default]
    Idle,
    Queued(InFlightRequest),
    Dispatching(InFlightRequest),
    Awaiting(AwaitingRequest),
    TimedOut {
        request: ReplayAnalysisRequest,
        message: String,
    },
    Failed {
        request: ReplayAnalysisRequest,
        message: String,
    },
}

impl ReplayRequestState {
    fn inflight(&self) -> Option<&InFlightRequest> {
        match self {
            Self::Queued(inflight) | Self::Dispatching(inflight) => Some(inflight),
            Self::Awaiting(awaiting) => Some(awaiting.inflight()),
            Self::Idle | Self::TimedOut { .. } | Self::Failed { .. } => None,
        }
    }

    fn request(&self) -> Option<&ReplayAnalysisRequest> {
        self.inflight().map(|inflight| &inflight.request)
    }

    pub(super) fn terminal(&self) -> Option<(&ReplayAnalysisRequest, &str)> {
        match self {
            Self::TimedOut { request, message } | Self::Failed { request, message } => {
                Some((request, message.as_str()))
            }
            Self::Idle | Self::Queued(_) | Self::Dispatching(_) | Self::Awaiting(_) => None,
        }
    }

    fn queued_mut(&mut self) -> Option<&mut InFlightRequest> {
        match self {
            Self::Queued(inflight) => Some(inflight),
            Self::Dispatching(_) | Self::Awaiting(_) | Self::Idle => None,
            Self::TimedOut { .. } | Self::Failed { .. } => None,
        }
    }

    fn is_blocking(&self) -> bool {
        self.inflight().is_some()
    }

    fn dispatch_state(&self) -> Option<&'static str> {
        match self {
            Self::Queued(_) | Self::Dispatching(_) => Some("Sending replay change"),
            Self::Awaiting(_) => Some("Applying replay change"),
            Self::Idle | Self::TimedOut { .. } | Self::Failed { .. } => None,
        }
    }

    fn deadline(&self) -> Option<Instant> {
        let inflight = self.inflight()?;
        let cancel = match self {
            Self::Awaiting(AwaitingRequest::Export(export)) => match &export.cancel {
                Some(ExportCancelState::Sent { deadline }) => Some(*deadline),
                Some(ExportCancelState::Outbound(_)) | None => None,
            },
            _ => None,
        };
        Some(cancel.map_or(inflight.deadline, |cancel| cancel.min(inflight.deadline)))
    }

    fn queue(&mut self, request: ReplayAnalysisRequest, now: Instant) {
        *self = Self::Queued(InFlightRequest {
            request,
            deadline: now + REQUEST_DISPATCH_DEADLINE,
        });
    }

    fn take_requests(&mut self, now: Instant) -> Vec<ReplayAnalysisRequest> {
        let Self::Queued(inflight) = self else {
            return Vec::new();
        };
        let request = inflight.request.clone();
        inflight.deadline = now + REQUEST_DISPATCH_DEADLINE;
        let inflight = inflight.clone();
        *self = Self::Dispatching(inflight);
        vec![request]
    }

    fn mark_dispatched(
        &mut self,
        generation: ReplaySessionGeneration,
        request_id: ReplayRequestId,
        now: Instant,
    ) -> bool {
        let Self::Dispatching(inflight) = self else {
            return false;
        };
        if inflight.request.generation != generation || inflight.request.request_id != request_id {
            return false;
        }
        let mut inflight = inflight.clone();
        inflight.deadline = now + REQUEST_RESULT_DEADLINE;
        *self = Self::Awaiting(AwaitingRequest::new(inflight));
        true
    }

    fn reject_queued_request(
        &mut self,
        generation: ReplaySessionGeneration,
        request_id: ReplayRequestId,
        message: String,
    ) -> Option<ReplayAnalysisRequest> {
        let (Self::Queued(inflight) | Self::Dispatching(inflight)) = self else {
            return None;
        };
        if inflight.request.generation != generation || inflight.request.request_id != request_id {
            return None;
        }
        let request = inflight.request.clone();
        *self = Self::Failed {
            request: request.clone(),
            message,
        };
        Some(request)
    }

    fn take_awaited_result(
        &mut self,
        generation: ReplaySessionGeneration,
        request_id: ReplayRequestId,
    ) -> Option<ReplayAnalysisRequest> {
        let Self::Awaiting(awaiting) = self else {
            return None;
        };
        let request = &awaiting.inflight().request;
        if request.generation != generation || request.request_id != request_id {
            return None;
        }
        let request = request.clone();
        *self = Self::Idle;
        Some(request)
    }

    fn extend_for_progress(
        &mut self,
        generation: ReplaySessionGeneration,
        request_id: ReplayRequestId,
        now: Instant,
    ) -> bool {
        let Self::Awaiting(awaiting) = self else {
            return false;
        };
        let inflight = awaiting.inflight_mut();
        if inflight.request.generation != generation || inflight.request.request_id != request_id {
            return false;
        }
        inflight.deadline = now + REQUEST_RESULT_DEADLINE;
        true
    }

    fn export_cancel_requested(&self) -> bool {
        matches!(
            self,
            Self::Awaiting(AwaitingRequest::Export(ExportInFlight {
                cancel: Some(_),
                ..
            }))
        )
    }

    fn can_cancel_export(&self) -> bool {
        matches!(
            self,
            Self::Awaiting(AwaitingRequest::Export(ExportInFlight { cancel: None, .. }))
        )
    }

    fn export_request_is_awaiting(&self) -> bool {
        matches!(self, Self::Awaiting(AwaitingRequest::Export(_)))
    }

    fn awaiting_export(
        &self,
        generation: ReplaySessionGeneration,
        request_id: ReplayRequestId,
    ) -> bool {
        matches!(
            self,
            Self::Awaiting(AwaitingRequest::Export(ExportInFlight { inflight, .. }))
                if inflight.request.generation == generation
                    && inflight.request.request_id == request_id
        )
    }

    fn request_export_cancel(&mut self) -> Option<ReplayExportCancelRequest> {
        let Self::Awaiting(AwaitingRequest::Export(export)) = self else {
            return None;
        };
        if export.cancel.is_some() {
            return None;
        }
        let request = ReplayExportCancelRequest {
            generation: export.inflight.request.generation,
            export_request_id: export.inflight.request.request_id,
        };
        export.cancel = Some(ExportCancelState::Outbound(request.clone()));
        Some(request)
    }

    fn take_export_cancel_requests(&mut self, now: Instant) -> Vec<ReplayExportCancelRequest> {
        let Self::Awaiting(AwaitingRequest::Export(export)) = self else {
            return Vec::new();
        };
        let Some(ExportCancelState::Outbound(request)) = &export.cancel else {
            return Vec::new();
        };
        let request = request.clone();
        export.cancel = Some(ExportCancelState::Sent {
            deadline: now + REQUEST_CANCEL_DEADLINE,
        });
        vec![request]
    }

    fn expire_export_cancel(&mut self, now: Instant) -> Option<String> {
        let Self::Awaiting(AwaitingRequest::Export(export)) = self else {
            return None;
        };
        let Some(ExportCancelState::Sent { deadline }) = &export.cancel else {
            return None;
        };
        if now < *deadline {
            return None;
        }
        export.cancel = None;
        Some(format!(
            "Clip export cancellation was not acknowledged within {}. Cancel it again.",
            ui_design::format_duration(Some(DurationInput::Time(REQUEST_CANCEL_DEADLINE)))
        ))
    }

    fn cancel_delivery_failed(
        &mut self,
        generation: ReplaySessionGeneration,
        request_id: ReplayRequestId,
    ) -> bool {
        let Self::Awaiting(AwaitingRequest::Export(export)) = self else {
            return false;
        };
        if export.inflight.request.generation != generation
            || export.inflight.request.request_id != request_id
            || export.cancel.is_none()
        {
            return false;
        }
        export.cancel = None;
        true
    }

    fn expire(&mut self, now: Instant) -> Option<String> {
        let inflight = self.inflight()?;
        if now < inflight.deadline {
            return None;
        }
        let request = inflight.request.clone();
        let deadline_seconds = match self {
            Self::Awaiting(_) => REQUEST_RESULT_DEADLINE.as_secs(),
            _ => REQUEST_DISPATCH_DEADLINE.as_secs(),
        };
        let message = format!(
            "Replay change received no response within {deadline_seconds} s and was abandoned. Try again."
        );
        *self = Self::TimedOut {
            message: message.clone(),
            request,
        };
        Some(message)
    }
}

#[derive(Clone, Debug)]
pub(super) struct ScrubSeek {
    request_id: ReplayRequestId,
    target_us: u64,
    painted_after_sequence: u64,
    requested_at: Instant,
}

#[derive(Clone, Debug)]
pub(super) struct PendingScrubSeek {
    seek: ScrubSeek,
    target_frame_painted: bool,
}

impl PendingScrubSeek {
    fn mark_painted(&mut self, sequence: u64, sensor_time_us: u64) {
        if sequence > self.seek.painted_after_sequence && sensor_time_us == self.seek.target_us {
            self.target_frame_painted = true;
        }
    }

    fn accept(self) -> PaintingScrubSeek {
        PaintingScrubSeek {
            seek: self.seek,
            target_frame_painted: self.target_frame_painted,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct PaintingScrubSeek {
    seek: ScrubSeek,
    target_frame_painted: bool,
}

impl PaintingScrubSeek {
    fn mark_painted(&mut self, sequence: u64, sensor_time_us: u64) {
        if sequence > self.seek.painted_after_sequence && sensor_time_us == self.seek.target_us {
            self.target_frame_painted = true;
        }
    }

    fn is_painted(&self) -> bool {
        self.target_frame_painted
    }
}

#[derive(Clone, Debug)]
pub(super) struct ScrubSession {
    initial_us: u64,
    target_us: u64,
    resume_playback: bool,
    pending: Option<PendingScrubSeek>,
    painting: Option<PaintingScrubSeek>,
}

#[derive(Clone, Debug, Default)]
pub(super) enum ScrubState {
    #[default]
    Idle,
    Dragging(ScrubSession),
    Released(ScrubSession),
    Settling {
        painting: PaintingScrubSeek,
        resume_playback: bool,
    },
    Resuming,
}

impl ScrubState {
    fn session(&self) -> Option<&ScrubSession> {
        match self {
            Self::Dragging(session) | Self::Released(session) => Some(session),
            Self::Idle | Self::Settling { .. } | Self::Resuming => None,
        }
    }

    fn session_mut(&mut self) -> Option<&mut ScrubSession> {
        match self {
            Self::Dragging(session) | Self::Released(session) => Some(session),
            Self::Idle | Self::Settling { .. } | Self::Resuming => None,
        }
    }

    fn pending(&self) -> Option<&PendingScrubSeek> {
        self.session().and_then(|session| session.pending.as_ref())
    }

    fn target_us(&self) -> Option<u64> {
        self.session().map(|session| session.target_us)
    }

    fn in_progress(&self) -> bool {
        matches!(self, Self::Dragging(_) | Self::Released(_) | Self::Resuming)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StepDirection {
    Backward,
    Forward,
}

#[derive(Clone, Debug)]
pub struct ReplayAnalysisController {
    pub(super) host: ReplayHostContext,
    pub(super) connected: Option<(ReplaySessionGeneration, ReplayAnalysisSnapshot)>,
    pub(super) draft_filters: Option<ReplayFilterChain>,
    pub(super) request: ReplayRequestState,
    pub(super) export_progress: Option<ClipExportProgress>,
    next_request_id: u64,
    pub(super) scrub: ScrubState,
    pub(super) seek_settle_target_us: Option<u64>,
    pub(super) playback_cursor_clock: Option<PlaybackCursorClock>,
    step_after_pause: Option<StepDirection>,
    last_painted_preview_sequence: Option<u64>,
    painted_cursor_us: Option<u64>,
    last_scrub_paint_latency: Option<Duration>,
    pending_relocation: Option<PathBuf>,
    pending_playback_loop: Option<bool>,
    last_message: Option<String>,
    clock: Rc<dyn ReplayClock>,
}

impl Default for ReplayAnalysisController {
    fn default() -> Self {
        Self::with_clock(SystemClock)
    }
}

impl ReplayAnalysisController {
    pub(super) fn with_clock(clock: impl ReplayClock + 'static) -> Self {
        Self {
            host: ReplayHostContext::default(),
            connected: None,
            draft_filters: None,
            request: ReplayRequestState::Idle,
            export_progress: None,
            next_request_id: 0,
            scrub: ScrubState::Idle,
            seek_settle_target_us: None,
            playback_cursor_clock: None,
            step_after_pause: None,
            last_painted_preview_sequence: None,
            painted_cursor_us: None,
            last_scrub_paint_latency: None,
            pending_relocation: None,
            pending_playback_loop: None,
            last_message: None,
            clock: Rc::new(clock),
        }
    }

    fn now(&self) -> Instant {
        self.clock.now()
    }

    pub fn host_context(&self) -> ReplayHostContext {
        self.host.clone()
    }

    pub fn gate(&self) -> ReplayTransportGate {
        if self.host.source != Source::Replay {
            ReplayTransportGate::ReplayOnly
        } else if self.host.live_session_active {
            ReplayTransportGate::LiveSession
        } else if self.host.live_recording_active {
            ReplayTransportGate::LiveRecording
        } else if self.host.replay_analysis_error.is_some() {
            ReplayTransportGate::Failed
        } else if !self.host.replay_session_active {
            ReplayTransportGate::Inactive
        } else if self.connected.is_none() {
            ReplayTransportGate::Connecting
        } else {
            ReplayTransportGate::Connected
        }
    }

    pub fn can_interact(&self) -> bool {
        self.gate() == ReplayTransportGate::Connected
    }

    pub fn can_edit_filters(&self) -> bool {
        self.can_interact() && !self.request.is_blocking()
    }

    pub fn pending_request(&self) -> Option<&ReplayAnalysisRequest> {
        self.request.request()
    }

    pub fn export_progress(&self) -> Option<&ClipExportProgress> {
        self.export_progress.as_ref()
    }

    pub fn export_cancel_requested(&self) -> bool {
        self.request.export_cancel_requested()
    }

    pub fn can_cancel_export(&self) -> bool {
        self.can_interact() && self.request.can_cancel_export()
    }

    pub fn pending_dispatch_state(&self) -> Option<&'static str> {
        self.request.dispatch_state()
    }

    pub fn snapshot(&self) -> Option<&ReplayAnalysisSnapshot> {
        self.connected.as_ref().map(|(_, snapshot)| snapshot)
    }

    pub fn displayed_cursor_us(&self) -> Option<u64> {
        self.displayed_cursor_us_at(self.now())
    }

    pub(crate) fn playback_intent_at(&self, now: Instant) -> Option<PlaybackIntent> {
        let timeline = &self.snapshot()?.timeline;
        let cursor_us = self.displayed_cursor_us_at(now)?;
        Some(PlaybackIntent::for_playback(
            timeline.playing,
            timeline.playback_loop,
            cursor_us,
            timeline.sensor_time_range.end_us_inclusive,
        ))
    }

    pub fn effective_playback_loop(&self) -> Option<bool> {
        if let Some(enabled) = self.pending_playback_loop {
            return Some(enabled);
        }
        if let Some(ReplayOperation::SetPlaybackLoop { enabled }) =
            self.request.request().map(|request| &request.operation)
        {
            return Some(*enabled);
        }
        self.snapshot()
            .map(|snapshot| snapshot.timeline.playback_loop)
    }

    pub fn displayed_cursor_us_at(&self, now: Instant) -> Option<u64> {
        let timeline = &self.snapshot()?.timeline;
        if let Some(target_us) = self.scrub_target_us() {
            return Some(target_us);
        }
        if !timeline.playing {
            return Some(timeline.cursor_us);
        }
        Some(self.playback_cursor_clock.map_or_else(
            || self.painted_cursor_us.unwrap_or(timeline.cursor_us),
            |clock| clock.cursor_us(now, timeline.sensor_time_range, timeline.loop_bounds()),
        ))
    }

    pub fn cursor_animation_active_at(&self, now: Instant) -> bool {
        self.can_interact()
            && self.snapshot().is_some_and(|snapshot| {
                let timeline = &snapshot.timeline;
                timeline.playing
                    && !self.scrub.in_progress()
                    && self.playback_cursor_clock.is_some()
                    && (timeline.playback_loop
                        || self.displayed_cursor_us_at(now).is_some_and(|cursor_us| {
                            cursor_us < timeline.sensor_time_range.end_us_inclusive
                        }))
            })
    }

    pub fn ensure_playback_cursor_clock_at(&mut self, now: Instant) {
        let Some((playing, rate)) = self
            .snapshot()
            .map(|snapshot| (snapshot.timeline.playing, snapshot.timeline.rate))
        else {
            self.playback_cursor_clock = None;
            return;
        };
        if !playing {
            self.playback_cursor_clock = None;
            return;
        }
        if self
            .playback_cursor_clock
            .is_none_or(|clock| clock.rate != rate)
        {
            self.reset_playback_cursor_at(now);
        }
    }

    pub(super) fn reset_playback_cursor_at(&mut self, now: Instant) {
        let painted_cursor_us = self.painted_cursor_us;
        self.playback_cursor_clock = self.snapshot().and_then(|snapshot| {
            let timeline = &snapshot.timeline;
            if !timeline.playing {
                return None;
            }
            let anchor_sensor_time_us = painted_cursor_us
                .filter(|sensor_time_us| timeline.sensor_time_range.contains(*sensor_time_us))
                .unwrap_or(timeline.cursor_us);
            Some(PlaybackCursorClock {
                anchor_sensor_time_us,
                anchored_at: now,
                rate: timeline.rate,
            })
        });
    }

    fn anchor_playback_cursor_at(&mut self, sensor_time_us: u64, now: Instant) {
        let Some(rate) = self
            .snapshot()
            .filter(|snapshot| snapshot.timeline.playing)
            .map(|snapshot| snapshot.timeline.rate)
        else {
            return;
        };
        self.playback_cursor_clock = Some(PlaybackCursorClock {
            anchor_sensor_time_us: sensor_time_us,
            anchored_at: now,
            rate,
        });
    }

    pub fn draft_filters(&self) -> Option<&ReplayFilterChain> {
        self.draft_filters.as_ref()
    }

    pub fn filters_dirty(&self) -> bool {
        self.connected
            .as_ref()
            .zip(self.draft_filters.as_ref())
            .is_some_and(|((_, snapshot), draft)| snapshot.filters != *draft)
    }

    pub fn last_message(&self) -> Option<&str> {
        self.last_message.as_deref()
    }

    pub fn set_host_context(&mut self, host: ReplayHostContext) {
        let now = self.now();
        self.set_host_context_at(host, now);
    }

    pub(super) fn set_host_context_at(&mut self, host: ReplayHostContext, now: Instant) {
        if host != self.host {
            let source_changed = host.source != self.host.source;
            let generation_changed = host.source_generation != self.host.source_generation;
            let source_locked = host.source != Source::Replay
                || host.live_session_active
                || host.live_recording_active;
            let replay_unavailable = host.source == Source::Replay
                && (!host.replay_session_active || host.replay_analysis_error.is_some());
            self.host = host;
            self.scrub = ScrubState::Idle;
            self.step_after_pause = None;
            if source_changed || generation_changed {
                self.last_painted_preview_sequence = None;
                self.painted_cursor_us = None;
                self.last_scrub_paint_latency = None;
                self.seek_settle_target_us = None;
            }
            if source_changed || generation_changed || replay_unavailable {
                self.connected = None;
                self.draft_filters = None;
                self.request = ReplayRequestState::Idle;
                self.export_progress = None;
                self.pending_relocation = None;
                self.pending_playback_loop = None;
                self.last_message = None;
            } else if source_locked {
                self.request = ReplayRequestState::Idle;
                self.export_progress = None;
            }
            self.reset_playback_cursor_at(now);
        }
    }

    #[cfg(test)]
    pub fn accept_timeline(
        &mut self,
        generation: ReplaySessionGeneration,
        snapshot: ReplayAnalysisSnapshot,
    ) -> Result<bool, ReplayControllerError> {
        let now = self.now();
        self.accept_timeline_at(generation, snapshot, now)
    }

    pub(super) fn accept_timeline_at(
        &mut self,
        generation: ReplaySessionGeneration,
        snapshot: ReplayAnalysisSnapshot,
        now: Instant,
    ) -> Result<bool, ReplayControllerError> {
        self.ensure_source_context()?;
        snapshot.validate()?;
        if let Some((current_generation, current_snapshot)) = self.connected.as_ref() {
            if generation < *current_generation {
                return Ok(false);
            }
            if generation == *current_generation {
                let same_source =
                    snapshot.timeline.source_path == current_snapshot.timeline.source_path;
                if !same_source {
                    return Err(ReplayControllerError::InvalidSnapshot(
                        ReplaySnapshotError::StopReplayBeforeOpeningAnother,
                    ));
                }
                let preserve_dirty_draft = self.filters_dirty();
                let applied_filters = snapshot.filters.clone();
                self.connected = Some((generation, snapshot));
                if !preserve_dirty_draft {
                    self.draft_filters = Some(applied_filters);
                }
                self.reset_playback_cursor_at(now);
                self.last_message = None;
                return Ok(true);
            }
        }
        self.connected = Some((generation, snapshot.clone()));
        self.draft_filters = Some(snapshot.filters);
        self.request = ReplayRequestState::Idle;
        self.step_after_pause = None;
        self.export_progress = None;
        self.next_request_id = 0;
        self.scrub = ScrubState::Idle;
        self.seek_settle_target_us = None;
        self.last_painted_preview_sequence = None;
        self.painted_cursor_us = None;
        self.last_scrub_paint_latency = None;
        self.pending_playback_loop = None;
        self.last_message = None;
        self.reset_playback_cursor_at(now);
        Ok(true)
    }

    pub fn accept_timeline_for_source(
        &mut self,
        source_generation: u64,
        generation: ReplaySessionGeneration,
        snapshot: ReplayAnalysisSnapshot,
    ) -> Result<bool, ReplayControllerError> {
        if !self.host.replay_session_active
            || self.host.source_generation != Some(source_generation)
            || self.host.replay_analysis_error.is_some()
        {
            return Ok(false);
        }
        let now = self.now();
        self.accept_timeline_at(generation, snapshot, now)
    }

    pub fn begin_scrub(&mut self) -> Result<(), ReplayControllerError> {
        let now = self.now();
        self.begin_scrub_at(now)
    }

    pub(super) fn begin_scrub_at(&mut self, now: Instant) -> Result<(), ReplayControllerError> {
        self.ensure_action_available()?;
        let cursor_us = self
            .displayed_cursor_us_at(now)
            .ok_or(ReplayControllerError::NoTimeline)?;
        let playing = self
            .snapshot()
            .ok_or(ReplayControllerError::NoTimeline)?
            .timeline
            .playing;
        self.scrub = ScrubState::Dragging(ScrubSession {
            initial_us: cursor_us,
            target_us: cursor_us,
            resume_playback: playing,
            pending: None,
            painting: None,
        });
        self.last_scrub_paint_latency = None;
        self.last_message = None;
        self.seek_settle_target_us = None;
        self.playback_cursor_clock = None;
        if playing {
            self.queue_at(ReplayOperation::SetPlayback { playing: false }, now)?;
        }
        Ok(())
    }

    pub fn update_scrub(&mut self, sensor_time_us: u64) -> Result<(), ReplayControllerError> {
        let now = self.now();
        self.update_scrub_at(sensor_time_us, now)
    }

    pub(super) fn update_scrub_at(
        &mut self,
        sensor_time_us: u64,
        now: Instant,
    ) -> Result<(), ReplayControllerError> {
        self.ensure_source_context()?;
        if self.connected.is_none() {
            return Err(ReplayControllerError::TransportUnavailable);
        }
        let range = self
            .snapshot()
            .ok_or(ReplayControllerError::NoTimeline)?
            .timeline
            .sensor_time_range;
        if !range.contains(sensor_time_us) {
            return Err(ReplayControllerError::InvalidRange(
                ReplayRangeError::PlayPositionOutsideRecording,
            ));
        }
        match &self.scrub {
            ScrubState::Idle => {
                return Err(ReplayControllerError::InvalidParameters(
                    ReplayParameterError::ScrubNotActive,
                ));
            }
            ScrubState::Released(_) | ScrubState::Settling { .. } | ScrubState::Resuming => {
                return Err(ReplayControllerError::InvalidParameters(
                    ReplayParameterError::ScrubReleased,
                ));
            }
            ScrubState::Dragging(_) => {}
        }
        let mut queue_seek = false;
        let request = &mut self.request;
        if let ScrubState::Dragging(session) = &mut self.scrub {
            session.target_us = sensor_time_us;
            if let Some(inflight) = request.queued_mut()
                && matches!(inflight.request.operation, ReplayOperation::Seek { .. })
            {
                inflight.request.operation = ReplayOperation::Seek {
                    sensor_time_us,
                    reset_temporal_state: true,
                };
                if let Some(pending) = session.pending.as_mut() {
                    pending.seek.target_us = sensor_time_us;
                }
            } else if session.pending.is_none() {
                queue_seek = true;
            }
        }
        if queue_seek {
            self.queue_scrub_seek_at(now)?;
        }
        Ok(())
    }

    pub fn scrub_target_us(&self) -> Option<u64> {
        self.scrub.target_us()
    }

    pub fn scrub_in_progress(&self) -> bool {
        self.scrub.in_progress()
    }

    pub fn release_scrub(&mut self) -> Result<Option<ReplayRequestId>, ReplayControllerError> {
        let now = self.now();
        self.release_scrub_at(now)
    }

    pub(super) fn release_scrub_at(
        &mut self,
        now: Instant,
    ) -> Result<Option<ReplayRequestId>, ReplayControllerError> {
        self.ensure_source_context()?;
        if self.connected.is_none() {
            return Err(ReplayControllerError::TransportUnavailable);
        }
        let state = std::mem::replace(&mut self.scrub, ScrubState::Idle);
        self.scrub = match state {
            ScrubState::Idle => return Ok(None),
            ScrubState::Dragging(session) => ScrubState::Released(session),
            other => other,
        };
        let pending_request_id = self.request.request().map(|request| request.request_id);
        Ok(self.advance_scrub_at(now)?.or(pending_request_id))
    }

    pub fn cancel_scrub(&mut self) -> Result<Option<ReplayRequestId>, ReplayControllerError> {
        let now = self.now();
        self.cancel_scrub_at(now)
    }

    pub(super) fn cancel_scrub_at(
        &mut self,
        now: Instant,
    ) -> Result<Option<ReplayRequestId>, ReplayControllerError> {
        self.ensure_source_context()?;
        if self.connected.is_none() {
            return Err(ReplayControllerError::TransportUnavailable);
        }
        let request = &mut self.request;
        let session = match &mut self.scrub {
            ScrubState::Dragging(session) | ScrubState::Released(session) => session,
            ScrubState::Idle | ScrubState::Settling { .. } | ScrubState::Resuming => {
                return Ok(None);
            }
        };
        let target_us = session.initial_us;
        session.target_us = target_us;
        if let Some(inflight) = request.queued_mut()
            && matches!(inflight.request.operation, ReplayOperation::Seek { .. })
        {
            inflight.request.operation = ReplayOperation::Seek {
                sensor_time_us: target_us,
                reset_temporal_state: true,
            };
            if let Some(pending) = session.pending.as_mut() {
                pending.seek.target_us = target_us;
            }
        }
        let state = std::mem::replace(&mut self.scrub, ScrubState::Idle);
        self.scrub = match state {
            ScrubState::Dragging(session) | ScrubState::Released(session) => {
                ScrubState::Released(session)
            }
            other => other,
        };
        self.last_message =
            Some("Timeline drag cancelled; restoring its starting position.".into());
        let pending_request_id = self.request.request().map(|request| request.request_id);
        Ok(self.advance_scrub_at(now)?.or(pending_request_id))
    }

    pub fn preview_frame_painted(&mut self, sequence: u64, sensor_time_us: u64) -> bool {
        let now = self.now();
        self.preview_frame_painted_at(sequence, sensor_time_us, now)
    }

    pub(super) fn preview_frame_painted_at(
        &mut self,
        sequence: u64,
        sensor_time_us: u64,
        now: Instant,
    ) -> bool {
        let Some(snapshot) = self.snapshot() else {
            return false;
        };
        if !snapshot.timeline.sensor_time_range.contains(sensor_time_us) {
            return false;
        }
        let settles_seek = self
            .seek_settle_target_us
            .is_none_or(|target_us| target_us == sensor_time_us);
        let follows_playback =
            snapshot.timeline.playing && !self.scrub.in_progress() && settles_seek;
        let bounds = snapshot.timeline.sensor_time_range;
        let loop_bounds = snapshot.timeline.loop_bounds();
        if self
            .last_painted_preview_sequence
            .is_some_and(|previous| sequence <= previous)
        {
            return false;
        }
        self.last_painted_preview_sequence = Some(sequence);
        let previous_painted = self.painted_cursor_us;
        let cursor_changed = follows_playback && previous_painted != Some(sensor_time_us);
        if follows_playback {
            let settles_explicit_seek = self.seek_settle_target_us.is_some();
            let wrapped_backward = previous_painted.is_some_and(|prev| sensor_time_us < prev);
            let loop_drifted = loop_bounds.is_some()
                && self.playback_cursor_clock.is_some_and(|clock| {
                    clock
                        .cursor_us(now, bounds, loop_bounds)
                        .abs_diff(sensor_time_us)
                        > 50_000
                });
            self.painted_cursor_us = Some(sensor_time_us);
            if settles_explicit_seek
                || self.playback_cursor_clock.is_none()
                || wrapped_backward
                || loop_drifted
            {
                self.anchor_playback_cursor_at(sensor_time_us, now);
            }
            self.seek_settle_target_us = None;
        }
        self.mark_scrub_paint(sequence, sensor_time_us);
        self.acknowledge_scrub_paint_at(now) || cursor_changed
    }

    fn mark_scrub_paint(&mut self, sequence: u64, sensor_time_us: u64) {
        match &mut self.scrub {
            ScrubState::Dragging(session) | ScrubState::Released(session) => {
                if let Some(pending) = session.pending.as_mut() {
                    pending.mark_painted(sequence, sensor_time_us);
                }
                if let Some(painting) = session.painting.as_mut() {
                    painting.mark_painted(sequence, sensor_time_us);
                }
            }
            ScrubState::Settling { painting, .. } => {
                painting.mark_painted(sequence, sensor_time_us)
            }
            ScrubState::Idle | ScrubState::Resuming => {}
        }
    }

    fn acknowledge_scrub_paint_at(&mut self, now: Instant) -> bool {
        enum ScrubPaintOwner {
            Session,
            Settling,
        }

        let observation = match &self.scrub {
            ScrubState::Dragging(session) | ScrubState::Released(session) => session
                .painting
                .as_ref()
                .filter(|painting| painting.is_painted())
                .map(|painting| {
                    (
                        ScrubPaintOwner::Session,
                        now.saturating_duration_since(painting.seek.requested_at),
                    )
                }),
            ScrubState::Settling { painting, .. } => painting.is_painted().then(|| {
                (
                    ScrubPaintOwner::Settling,
                    now.saturating_duration_since(painting.seek.requested_at),
                )
            }),
            ScrubState::Idle | ScrubState::Resuming => None,
        };
        let Some((owner, latency)) = observation else {
            return false;
        };
        self.last_scrub_paint_latency = Some(latency);
        match owner {
            ScrubPaintOwner::Session => {
                if let Some(session) = self.scrub.session_mut() {
                    session.painting = None;
                }
                if let Err(error) = self.advance_scrub_at(now) {
                    self.last_message = Some(error.to_string());
                }
            }
            ScrubPaintOwner::Settling => {
                let resume_playback = matches!(
                    &self.scrub,
                    ScrubState::Settling {
                        resume_playback: true,
                        ..
                    }
                );
                let playing = self
                    .snapshot()
                    .is_some_and(|snapshot| snapshot.timeline.playing);
                if resume_playback && !playing {
                    self.scrub = ScrubState::Resuming;
                    if let Err(error) =
                        self.queue_at(ReplayOperation::SetPlayback { playing: true }, now)
                    {
                        self.last_message = Some(error.to_string());
                    }
                } else {
                    self.scrub = ScrubState::Idle;
                }
            }
        }
        true
    }

    pub fn last_scrub_paint_latency(&self) -> Option<Duration> {
        self.last_scrub_paint_latency
    }

    fn queue_scrub_seek_at(
        &mut self,
        now: Instant,
    ) -> Result<Option<ReplayRequestId>, ReplayControllerError> {
        if self.request.is_blocking() {
            return Ok(None);
        }
        let Some(session) = self.scrub.session() else {
            return Ok(None);
        };
        if session.pending.is_some() {
            return Ok(None);
        }
        let target_us = session.target_us;
        let current = self
            .snapshot()
            .ok_or(ReplayControllerError::NoTimeline)?
            .timeline
            .cursor_us;
        if target_us == current {
            return Ok(None);
        }
        let request_id = self.queue_at(
            ReplayOperation::Seek {
                sensor_time_us: target_us,
                reset_temporal_state: true,
            },
            now,
        )?;
        let painted_after_sequence = self.last_painted_preview_sequence.unwrap_or(0);
        if let Some(session) = self.scrub.session_mut() {
            session.pending = Some(PendingScrubSeek {
                seek: ScrubSeek {
                    request_id,
                    target_us,
                    painted_after_sequence,
                    requested_at: now,
                },
                target_frame_painted: false,
            });
        }
        Ok(Some(request_id))
    }

    fn advance_scrub_at(
        &mut self,
        now: Instant,
    ) -> Result<Option<ReplayRequestId>, ReplayControllerError> {
        enum ScrubNext {
            Hold,
            QueueSeek,
            ResumePlayback,
            Finish,
            Settle(PaintingScrubSeek, bool),
        }

        if let Some(request) = self.request.request() {
            return Ok(Some(request.request_id));
        }
        let timeline_cursor_us = self
            .snapshot()
            .ok_or(ReplayControllerError::NoTimeline)?
            .timeline
            .cursor_us;
        let played = self
            .snapshot()
            .is_some_and(|snapshot| snapshot.timeline.playing);
        let mut state = std::mem::replace(&mut self.scrub, ScrubState::Idle);
        let next = match &mut state {
            ScrubState::Idle | ScrubState::Resuming => ScrubNext::Hold,
            ScrubState::Dragging(session) => {
                if session.target_us != timeline_cursor_us && session.pending.is_none() {
                    ScrubNext::QueueSeek
                } else {
                    ScrubNext::Hold
                }
            }
            ScrubState::Released(session) => {
                if session.pending.is_some() {
                    ScrubNext::Hold
                } else if session.target_us != timeline_cursor_us {
                    ScrubNext::QueueSeek
                } else if let Some(painting) = session.painting.take() {
                    ScrubNext::Settle(painting, session.resume_playback)
                } else if session.resume_playback && !played {
                    ScrubNext::ResumePlayback
                } else {
                    ScrubNext::Finish
                }
            }
            ScrubState::Settling {
                painting,
                resume_playback,
            } => {
                if painting.is_painted() {
                    if *resume_playback && !played {
                        ScrubNext::ResumePlayback
                    } else {
                        ScrubNext::Finish
                    }
                } else {
                    ScrubNext::Hold
                }
            }
        };
        self.scrub = match &next {
            ScrubNext::Hold | ScrubNext::QueueSeek => state,
            ScrubNext::ResumePlayback => ScrubState::Resuming,
            ScrubNext::Finish => ScrubState::Idle,
            ScrubNext::Settle(painting, resume_playback) => ScrubState::Settling {
                painting: painting.clone(),
                resume_playback: *resume_playback,
            },
        };
        match next {
            ScrubNext::QueueSeek => self.queue_scrub_seek_at(now),
            ScrubNext::ResumePlayback => self
                .queue_at(ReplayOperation::SetPlayback { playing: true }, now)
                .map(Some),
            ScrubNext::Hold | ScrubNext::Finish | ScrubNext::Settle(_, _) => Ok(None),
        }
    }

    fn reconcile_scrub_result(
        &mut self,
        request_id: ReplayRequestId,
        operation: &ReplayOperation,
        _preview_sequence: Option<u64>,
        now: Instant,
    ) {
        match operation {
            ReplayOperation::SetPlayback { playing: false } => {
                if self
                    .snapshot()
                    .is_some_and(|snapshot| !snapshot.timeline.playing)
                {
                    if let Err(error) = self.advance_scrub_at(now) {
                        self.last_message = Some(error.to_string());
                    }
                } else {
                    self.scrub = ScrubState::Idle;
                }
            }
            ReplayOperation::Seek { sensor_time_us, .. } => {
                let accepted = self
                    .snapshot()
                    .is_some_and(|snapshot| snapshot.timeline.cursor_us == *sensor_time_us);
                let Some(pending) = self.scrub.pending() else {
                    return;
                };
                if pending.seek.request_id != request_id
                    || pending.seek.target_us != *sensor_time_us
                {
                    return;
                }
                if accepted {
                    if let Some(session) = self.scrub.session_mut()
                        && let Some(pending) = session.pending.take()
                    {
                        session.painting = Some(pending.accept());
                    }
                    if !self.acknowledge_scrub_paint_at(now)
                        && let Err(error) = self.advance_scrub_at(now)
                    {
                        self.last_message = Some(error.to_string());
                    }
                } else {
                    let resume_playback = self
                        .scrub
                        .session()
                        .is_some_and(|session| session.resume_playback);
                    self.scrub = ScrubState::Idle;
                    if resume_playback
                        && self
                            .snapshot()
                            .is_some_and(|snapshot| !snapshot.timeline.playing)
                    {
                        let last_message = self.last_message.clone();
                        let queued = self
                            .queue_at(ReplayOperation::SetPlayback { playing: true }, now);
                        self.last_message = match queued {
                            Ok(_) => last_message,
                            Err(error) => Some(error.to_string()),
                        };
                    }
                }
            }
            ReplayOperation::SetPlayback { playing: true } => {
                self.scrub = ScrubState::Idle;
            }
            _ => {}
        }
    }

    pub fn request_seek(
        &mut self,
        sensor_time_us: u64,
    ) -> Result<ReplayRequestId, ReplayControllerError> {
        let now = self.now();
        self.request_seek_at(sensor_time_us, now)
    }

    pub(super) fn request_seek_at(
        &mut self,
        sensor_time_us: u64,
        now: Instant,
    ) -> Result<ReplayRequestId, ReplayControllerError> {
        self.ensure_action_available()?;
        let range = self
            .snapshot()
            .ok_or(ReplayControllerError::NoTimeline)?
            .timeline
            .sensor_time_range;
        if !range.contains(sensor_time_us) {
            return Err(ReplayControllerError::InvalidRange(
                ReplayRangeError::PositionInsideRecording,
            ));
        }
        self.scrub = ScrubState::Idle;
        let request_id = self.queue_at(
            ReplayOperation::Seek {
                sensor_time_us,
                reset_temporal_state: true,
            },
            now,
        )?;
        self.seek_settle_target_us = Some(sensor_time_us);
        Ok(request_id)
    }

    pub fn request_relative_seek(
        &mut self,
        delta_us: i64,
    ) -> Result<ReplayRequestId, ReplayControllerError> {
        let timeline = &self
            .snapshot()
            .ok_or(ReplayControllerError::NoTimeline)?
            .timeline;
        let target = if delta_us >= 0 {
            timeline.cursor_us.saturating_add(delta_us as u64)
        } else {
            timeline.cursor_us.saturating_sub(delta_us.unsigned_abs())
        };
        let target = target.clamp(
            timeline.sensor_time_range.start_us,
            timeline.sensor_time_range.end_us_inclusive,
        );
        self.request_seek(target)
    }

    #[cfg(test)]
    pub fn request_playback(
        &mut self,
        playing: bool,
    ) -> Result<ReplayRequestId, ReplayControllerError> {
        let now = self.now();
        self.request_playback_at(playing, now)
    }

    pub(super) fn request_playback_at(
        &mut self,
        playing: bool,
        now: Instant,
    ) -> Result<ReplayRequestId, ReplayControllerError> {
        self.ensure_action_available()?;
        self.queue_at(ReplayOperation::SetPlayback { playing }, now)
    }

    pub fn request_toggle_playback(&mut self) -> Result<ReplayRequestId, ReplayControllerError> {
        let now = self.now();
        let intent = self
            .playback_intent_at(now)
            .ok_or(ReplayControllerError::NoTimeline)?;
        self.request_playback_at(intent.requests_playback(), now)
    }

    pub fn request_source_relocation(
        &mut self,
        path: PathBuf,
    ) -> Result<Option<ReplayRequestId>, ReplayControllerError> {
        let now = self.now();
        self.ensure_source_context()?;
        if self.connected.is_none() {
            return Err(ReplayControllerError::TransportUnavailable);
        }
        if self.request.is_blocking() {
            self.pending_relocation = Some(path);
            return Ok(None);
        }
        self.queue_at(ReplayOperation::RelocateSource { path }, now)
            .map(Some)
    }

    fn flush_pending_relocation(&mut self, now: Instant) {
        let Some(path) = self.pending_relocation.clone() else {
            return;
        };
        if self.connected.is_none() || self.request.is_blocking() {
            return;
        }
        match self.queue_at(ReplayOperation::RelocateSource { path }, now) {
            Ok(_) => self.pending_relocation = None,
            Err(error) => self.last_message = Some(error.to_string()),
        }
    }

    pub fn request_rate(&mut self, rate: f64) -> Result<ReplayRequestId, ReplayControllerError> {
        let now = self.now();
        self.ensure_action_available()?;
        validate_playback_rate(rate).map_err(|source| {
            ReplayControllerError::InvalidParameters(ReplayParameterError::PlaybackRate { source })
        })?;
        self.queue_at(ReplayOperation::SetRate { rate }, now)
    }

    pub fn request_step_backward(&mut self) -> Result<ReplayRequestId, ReplayControllerError> {
        let now = self.now();
        self.request_step(false, now)
    }

    pub fn request_step_forward(&mut self) -> Result<ReplayRequestId, ReplayControllerError> {
        let now = self.now();
        self.request_step(true, now)
    }

    fn request_step(
        &mut self,
        forward: bool,
        now: Instant,
    ) -> Result<ReplayRequestId, ReplayControllerError> {
        self.ensure_action_available()?;
        let (playing, target, current) = {
            let timeline = &self
                .snapshot()
                .ok_or(ReplayControllerError::NoTimeline)?
                .timeline;
            let target = if forward {
                timeline.next_step_target_us
            } else {
                timeline.previous_step_target_us
            };
            (timeline.playing, target, timeline.cursor_us)
        };
        if playing {
            let request_id = self.queue_at(ReplayOperation::SetPlayback { playing: false }, now)?;
            self.step_after_pause = Some(if forward {
                StepDirection::Forward
            } else {
                StepDirection::Backward
            });
            self.seek_settle_target_us = target;
            return Ok(request_id);
        }
        let target = target.ok_or_else(|| {
            ReplayControllerError::InvalidRange(if forward {
                ReplayRangeError::NoLaterEvent
            } else {
                ReplayRangeError::NoEarlierEvent
            })
        })?;
        let operation = if forward {
            ReplayOperation::StepForward {
                from_sensor_time_us: current,
                to_sensor_time_us: target,
                reset_temporal_state: true,
            }
        } else {
            ReplayOperation::StepBackward {
                from_sensor_time_us: current,
                to_sensor_time_us: target,
                reset_temporal_state: true,
            }
        };
        let request_id = self.queue_at(operation, now)?;
        self.seek_settle_target_us = Some(target);
        Ok(request_id)
    }

    pub fn request_set_in_point(&mut self) -> Result<ReplayRequestId, ReplayControllerError> {
        let now = self.now();
        self.ensure_action_available()?;
        let timeline = &self
            .snapshot()
            .ok_or(ReplayControllerError::NoTimeline)?
            .timeline;
        if timeline
            .out_point_us_exclusive()
            .is_some_and(|end| u128::from(timeline.cursor_us) >= end)
        {
            return Err(ReplayControllerError::InvalidRange(
                ReplayRangeError::InPointBeforeOutPoint,
            ));
        }
        let sensor_time_us = timeline.cursor_us;
        self.queue_at(ReplayOperation::SetInPoint { sensor_time_us }, now)
    }

    pub fn request_set_out_point(&mut self) -> Result<ReplayRequestId, ReplayControllerError> {
        let now = self.now();
        self.ensure_action_available()?;
        let timeline = &self
            .snapshot()
            .ok_or(ReplayControllerError::NoTimeline)?
            .timeline;
        if timeline
            .in_point_us()
            .is_some_and(|start| timeline.cursor_us <= start)
            || timeline.cursor_us == timeline.sensor_time_range.start_us
        {
            return Err(ReplayControllerError::InvalidRange(
                ReplayRangeError::OutPointAfterInPointAndStart,
            ));
        }
        let end_us_exclusive = u128::from(timeline.cursor_us);
        self.queue_at(ReplayOperation::SetOutPoint { end_us_exclusive }, now)
    }

    pub fn request_set_playback_loop(
        &mut self,
        enabled: bool,
    ) -> Result<Option<ReplayRequestId>, ReplayControllerError> {
        let now = self.now();
        self.ensure_source_context()?;
        if self.connected.is_none() {
            return Err(ReplayControllerError::TransportUnavailable);
        }
        if self.request.is_blocking() {
            self.pending_playback_loop = Some(enabled);
            return Ok(None);
        }
        self.pending_playback_loop = None;
        if self
            .snapshot()
            .is_some_and(|snapshot| snapshot.timeline.playback_loop == enabled)
        {
            return Ok(None);
        }
        self.queue_at(ReplayOperation::SetPlaybackLoop { enabled }, now)
            .map(Some)
    }

    fn flush_pending_playback_loop(&mut self, now: Instant) {
        let Some(enabled) = self.pending_playback_loop else {
            return;
        };
        if self.connected.is_none() || self.request.is_blocking() {
            return;
        }
        if self
            .snapshot()
            .is_some_and(|snapshot| snapshot.timeline.playback_loop == enabled)
        {
            self.pending_playback_loop = None;
            return;
        }
        match self.queue_at(ReplayOperation::SetPlaybackLoop { enabled }, now) {
            Ok(_) => self.pending_playback_loop = None,
            Err(error) => self.last_message = Some(error.to_string()),
        }
    }

    fn validate_range_selection(
        &self,
        range: SensorTimeRange,
    ) -> Result<(), ReplayControllerError> {
        let bounds = self
            .snapshot()
            .ok_or(ReplayControllerError::NoTimeline)?
            .timeline
            .sensor_time_range;
        SensorTimeRange::new(range.start_us, range.end_us_exclusive)?;
        if !bounds.includes(range) {
            return Err(ReplayControllerError::InvalidRange(
                ReplayRangeError::RangeInsideRecording,
            ));
        }
        Ok(())
    }

    pub fn request_set_range(
        &mut self,
        range: SensorTimeRange,
    ) -> Result<ReplayRequestId, ReplayControllerError> {
        let now = self.now();
        self.ensure_action_available()?;
        self.validate_range_selection(range)?;
        self.queue_at(ReplayOperation::SetRange { range }, now)
    }

    pub fn request_select_range(
        &mut self,
        range: SensorTimeRange,
    ) -> Result<ReplayRequestId, ReplayControllerError> {
        let now = self.now();
        self.ensure_action_available()?;
        self.validate_range_selection(range)?;
        self.queue_at(ReplayOperation::SelectRange { range }, now)
    }

    pub fn replace_draft_filters(
        &mut self,
        filters: ReplayFilterChain,
    ) -> Result<(), ReplayControllerError> {
        self.ensure_editable()?;
        filters.validate_identity()?;
        self.draft_filters = Some(filters);
        self.last_message = None;
        Ok(())
    }

    pub fn add_filter(&mut self, kind: ReplayFilterKind) -> Result<(), ReplayControllerError> {
        self.ensure_editable()?;
        let (time, geometry) = self
            .snapshot()
            .map(|snapshot| {
                (
                    snapshot.timeline.sensor_time_range,
                    snapshot.timeline.geometry,
                )
            })
            .ok_or(ReplayControllerError::NoTimeline)?;
        let mut filters = self
            .draft_filters
            .clone()
            .ok_or(ReplayControllerError::NoTimeline)?;
        if filters.filters.iter().any(|filter| filter.kind() == kind) {
            return Err(ReplayControllerError::InvalidParameters(
                ReplayParameterError::FilterAlreadyInChain {
                    kind_label: kind.label(),
                },
            ));
        }
        let filter = match kind {
            ReplayFilterKind::TemporalRange => {
                super::filter::ReplayFilterSpec::TemporalRange(super::filter::TemporalRangeFilter {
                    start_us: time.start_us,
                    end_us_exclusive: time.end_us_exclusive(),
                })
            }
            ReplayFilterKind::SpatialRoi => {
                let side = 64_u32.min(geometry.width()).min(geometry.height()).max(1);
                let x_min = (geometry.width() - side) / 2;
                let y_min = (geometry.height() - side) / 2;
                super::filter::ReplayFilterSpec::SpatialRoi(super::filter::SpatialROIFilter {
                    x_min,
                    y_min,
                    x_max_exclusive: x_min + side,
                    y_max_exclusive: y_min + side,
                })
            }
            ReplayFilterKind::Polarity => {
                super::filter::ReplayFilterSpec::Polarity(super::filter::PolarityFilter {
                    include_on: true,
                    include_off: true,
                })
            }
            ReplayFilterKind::PerPixelRefractory => {
                super::filter::ReplayFilterSpec::PerPixelRefractory(
                    super::filter::PerPixelRefractoryFilter { refractory_us: 1 },
                )
            }
            ReplayFilterKind::SpatiotemporalNeighbor => {
                super::filter::ReplayFilterSpec::SpatiotemporalNeighbor(
                    super::filter::SpatiotemporalNeighborFilter {
                        time_window_us: 1,
                        radius_px: 1,
                        min_neighbors: 1,
                    },
                )
            }
        };
        filters.filters.push(filter);
        filters.validate_identity()?;
        filters.validate(time.as_exclusive_range(), geometry)?;
        self.replace_draft_filters(filters)
    }

    pub fn remove_filter(&mut self, index: usize) -> Result<(), ReplayControllerError> {
        self.ensure_editable()?;
        let mut filters = self
            .draft_filters
            .clone()
            .ok_or(ReplayControllerError::NoTimeline)?;
        if index >= filters.filters.len() {
            return Err(ReplayControllerError::InvalidParameters(
                ReplayParameterError::FilterNotInChain,
            ));
        }
        filters.filters.remove(index);
        self.replace_draft_filters(filters)
    }

    pub fn move_filter(&mut self, index: usize, upward: bool) -> Result<(), ReplayControllerError> {
        self.ensure_editable()?;
        let mut filters = self
            .draft_filters
            .clone()
            .ok_or(ReplayControllerError::NoTimeline)?;
        let target = if upward {
            index.checked_sub(1)
        } else if index + 1 < filters.filters.len() {
            Some(index + 1)
        } else {
            None
        }
        .ok_or(ReplayControllerError::InvalidParameters(
            ReplayParameterError::FilterAlreadyAtEnd,
        ))?;
        if index >= filters.filters.len() {
            return Err(ReplayControllerError::InvalidParameters(
                ReplayParameterError::FilterNotInChain,
            ));
        }
        filters.filters.swap(index, target);
        self.replace_draft_filters(filters)
    }

    pub fn update_filter_parameter(
        &mut self,
        field: ReplayFilterField,
        value: &str,
    ) -> Result<(), ReplayControllerError> {
        self.ensure_editable()?;
        let mut filters = self
            .draft_filters
            .clone()
            .ok_or(ReplayControllerError::NoTimeline)?;
        field.update(&mut filters, value)?;
        filters.validate_identity()?;
        self.replace_draft_filters(filters)
    }

    pub fn toggle_polarity(
        &mut self,
        index: usize,
        include_on: bool,
    ) -> Result<(), ReplayControllerError> {
        self.ensure_editable()?;
        let mut filters = self
            .draft_filters
            .clone()
            .ok_or(ReplayControllerError::NoTimeline)?;
        let Some(super::filter::ReplayFilterSpec::Polarity(polarity)) =
            filters.filters.get_mut(index)
        else {
            return Err(ReplayControllerError::InvalidParameters(
                ReplayParameterError::NotPolarityFilter,
            ));
        };
        if include_on {
            polarity.include_on = !polarity.include_on;
        } else {
            polarity.include_off = !polarity.include_off;
        }
        self.replace_draft_filters(filters)
    }

    pub fn request_apply_filters(&mut self) -> Result<ReplayRequestId, ReplayControllerError> {
        let now = self.now();
        self.ensure_action_available()?;
        let (range, geometry) = self
            .snapshot()
            .map(|snapshot| {
                (
                    snapshot.timeline.sensor_time_range.as_exclusive_range(),
                    snapshot.timeline.geometry,
                )
            })
            .ok_or(ReplayControllerError::NoTimeline)?;
        let filters = self
            .draft_filters
            .clone()
            .ok_or(ReplayControllerError::NoTimeline)?;
        filters.validate(range, geometry)?;
        if self
            .snapshot()
            .is_some_and(|snapshot| filters == snapshot.filters)
        {
            return Err(ReplayControllerError::NoChanges);
        }
        self.queue_at(
            ReplayOperation::SetFilters {
                filters,
                preserve_original_events: true,
                reset_temporal_state: true,
            },
            now,
        )
    }

    pub fn request_reset_filters(&mut self) -> Result<ReplayRequestId, ReplayControllerError> {
        let now = self.now();
        self.ensure_action_available()?;
        self.queue_at(
            ReplayOperation::ResetFilters {
                preserve_original_events: true,
                reset_temporal_state: true,
            },
            now,
        )
    }

    pub fn request_set_bypass(
        &mut self,
        bypassed: bool,
    ) -> Result<ReplayRequestId, ReplayControllerError> {
        let now = self.now();
        self.ensure_action_available()?;
        self.queue_at(
            ReplayOperation::SetBypass {
                bypassed,
                preserve_original_events: true,
                reset_temporal_state: true,
            },
            now,
        )
    }

    pub fn request_export_clip(
        &mut self,
        mode: ClipExportMode,
    ) -> Result<ReplayRequestId, ReplayControllerError> {
        let now = self.now();
        self.ensure_action_available()?;
        let (generation, range, filter_specs, output_path) = {
            let (generation, snapshot) = self
                .connected
                .as_ref()
                .ok_or(ReplayControllerError::NoTimeline)?;
            let range = validate_clip_export_request(
                snapshot,
                mode,
                self.filters_dirty(),
                &self.host.export_directory,
            )?;
            let request_id = ReplayRequestId(
                self.next_request_id
                    .checked_add(1)
                    .ok_or(ReplayControllerError::RequestSequenceExhausted)?,
            );
            let filter_specs = clip_filter_specs(snapshot, mode);
            let output_path = clip_output_path(
                &snapshot.timeline.source_path,
                &self.host.export_directory,
                range,
                mode,
                *generation,
                request_id,
            );
            (*generation, range, filter_specs, output_path)
        };
        self.queue_at(
            ReplayOperation::ExportClip {
                range,
                mode,
                filter_specs,
                output_path,
                source_generation: generation,
            },
            now,
        )
    }

    pub fn export_destination(&self, mode: ClipExportMode) -> Option<PathBuf> {
        if let Some(output_path) = self.request.request().and_then(|request| {
            if let ReplayOperation::ExportClip { output_path, .. } = &request.operation {
                Some(output_path)
            } else {
                None
            }
        }) {
            return Some(output_path.clone());
        }
        if self.host.export_directory.as_os_str().is_empty() {
            return None;
        }
        let (generation, snapshot) = self.connected.as_ref()?;
        let range = match snapshot.timeline.selection() {
            Ok(Some(range)) => range,
            Ok(None) | Err(_) => return None,
        };
        let request_id = ReplayRequestId(self.next_request_id.checked_add(1)?);
        Some(clip_output_path(
            &snapshot.timeline.source_path,
            &self.host.export_directory,
            range,
            mode,
            *generation,
            request_id,
        ))
    }

    pub fn take_requests(&mut self) -> Vec<ReplayAnalysisRequest> {
        let now = self.now();
        self.take_requests_at(now)
    }

    pub fn take_requests_at(&mut self, now: Instant) -> Vec<ReplayAnalysisRequest> {
        self.request.take_requests(now)
    }

    pub fn take_export_cancel_requests(&mut self) -> Vec<ReplayExportCancelRequest> {
        let now = self.now();
        self.take_export_cancel_requests_at(now)
    }

    pub fn take_export_cancel_requests_at(
        &mut self,
        now: Instant,
    ) -> Vec<ReplayExportCancelRequest> {
        self.request.take_export_cancel_requests(now)
    }

    pub fn request_cancel_export(&mut self) -> Result<(), ReplayControllerError> {
        self.ensure_source_context()?;
        if !self.can_cancel_export() {
            return Err(if self.request.export_request_is_awaiting() {
                ReplayControllerError::RequestPending
            } else {
                ReplayControllerError::NoExportPending
            });
        }
        if self.request.request_export_cancel().is_none() {
            return Err(ReplayControllerError::NoExportPending);
        }
        self.last_message = Some("Cancelling clip export; waiting for it to stop.".into());
        Ok(())
    }

    pub fn mark_dispatched(
        &mut self,
        generation: ReplaySessionGeneration,
        request_id: ReplayRequestId,
    ) -> bool {
        let now = self.now();
        self.mark_dispatched_at(generation, request_id, now)
    }

    pub fn mark_dispatched_at(
        &mut self,
        generation: ReplaySessionGeneration,
        request_id: ReplayRequestId,
        now: Instant,
    ) -> bool {
        let acknowledged = self.request.mark_dispatched(generation, request_id, now);
        if acknowledged {
            self.last_message = None;
        }
        acknowledged
    }

    pub fn reject_queued_request(
        &mut self,
        generation: ReplaySessionGeneration,
        request_id: ReplayRequestId,
        message: String,
    ) -> bool {
        let now = self.now();
        let last_message = format!("Replay change was not delivered: {message}. Try again.");
        let Some(request) =
            self.request
                .reject_queued_request(generation, request_id, last_message.clone())
        else {
            return false;
        };
        let operation = request.operation;
        self.step_after_pause = None;
        self.export_progress = None;
        if matches!(
            operation,
            ReplayOperation::Seek { .. }
                | ReplayOperation::StepBackward { .. }
                | ReplayOperation::StepForward { .. }
        ) {
            self.seek_settle_target_us = None;
        }
        self.last_message = Some(last_message);
        self.reconcile_scrub_result(request_id, &operation, None, now);
        self.flush_pending_playback_loop(now);
        true
    }

    pub fn cancel_delivery_failed(
        &mut self,
        generation: ReplaySessionGeneration,
        request_id: ReplayRequestId,
        message: String,
    ) -> bool {
        if !self.request.cancel_delivery_failed(generation, request_id) {
            return false;
        }
        self.last_message = Some(format!(
            "Clip export cancellation was not delivered: {message}"
        ));
        true
    }

    pub fn receive_progress(&mut self, event: ReplayAnalysisProgressEvent) -> bool {
        let now = self.now();
        self.receive_progress_at(event, now)
    }

    pub(super) fn receive_progress_at(
        &mut self,
        event: ReplayAnalysisProgressEvent,
        now: Instant,
    ) -> bool {
        let Some((generation, _)) = self.connected.as_ref() else {
            return false;
        };
        if event.generation != *generation
            || !self
                .request
                .awaiting_export(event.generation, event.request_id)
            || !event.progress.is_valid_after(self.export_progress.as_ref())
        {
            return false;
        }
        self.request
            .extend_for_progress(event.generation, event.request_id, now);
        self.export_progress = Some(event.progress);
        let Some(progress) = self.export_progress.as_ref() else {
            return false;
        };
        self.last_message = Some(format!(
            "Clip export · input {} / {} · selected {} / {} · {} decoded · {} output.",
            ui_design::format_count(Some(progress.input_events), CountUnit::Events),
            ui_design::format_count(Some(progress.input_triggers), CountUnit::Triggers),
            ui_design::format_count(Some(progress.selected_events), CountUnit::Events),
            ui_design::format_count(Some(progress.selected_triggers), CountUnit::Triggers),
            ui_design::format_binary_bytes(Some(progress.decoded_sensor_bytes)),
            ui_design::format_binary_bytes(Some(progress.output_payload_bytes))
        ));
        true
    }

    #[cfg(test)]
    pub fn receive_result(&mut self, result: ReplayAnalysisResult) -> bool {
        self.receive_result_with_preview(result, None)
    }

    pub fn receive_result_with_preview(
        &mut self,
        result: ReplayAnalysisResult,
        preview_sequence: Option<u64>,
    ) -> bool {
        let now = self.now();
        self.receive_result_with_preview_at(result, preview_sequence, now)
    }

    pub(super) fn receive_result_with_preview_at(
        &mut self,
        result: ReplayAnalysisResult,
        preview_sequence: Option<u64>,
        now: Instant,
    ) -> bool {
        let Some((generation, _)) = self.connected.as_ref() else {
            return false;
        };
        if result.generation != *generation {
            return false;
        }
        let Some(pending) = self
            .request
            .take_awaited_result(result.generation, result.request_id)
        else {
            return false;
        };
        let request_id = pending.request_id;
        let operation = pending.operation.clone();
        let step_after_pause = self.step_after_pause.take();
        let mut snapshot_applied = false;
        match result.outcome {
            ReplayAnalysisOutcome::Rejected(message) => {
                self.seek_settle_target_us = None;
                self.last_message = Some(format!("Could not apply the replay change: {message}"));
            }
            ReplayAnalysisOutcome::ExportFailed(message) => {
                if let ReplayOperation::ExportClip { mode, .. } = pending.operation {
                    self.last_message =
                        Some(format!("{} clip export failed: {message}", mode.label()));
                } else {
                    self.last_message =
                        Some("The clip export failed. No export is marked successful.".into());
                }
            }
            ReplayAnalysisOutcome::ExportCancelled(message) => {
                if let ReplayOperation::ExportClip { mode, .. } = pending.operation {
                    self.last_message = Some(format!(
                        "{} clip export was cancelled: {message}",
                        mode.label()
                    ));
                } else {
                    self.last_message = Some(
                        "The clip export was cancelled. No export is marked successful.".into(),
                    );
                }
            }
            ReplayAnalysisOutcome::Exported(receipt) => {
                self.reconcile_export(&pending, receipt);
            }
            ReplayAnalysisOutcome::Applied {
                snapshot,
                temporal_state_reset,
            } => {
                snapshot_applied =
                    self.reconcile_applied(&pending.operation, snapshot, temporal_state_reset, now);
            }
        }
        self.reconcile_scrub_result(request_id, &operation, preview_sequence, now);
        if let Some(direction) = step_after_pause
            && snapshot_applied
            && matches!(operation, ReplayOperation::SetPlayback { playing: false })
            && self
                .snapshot()
                .is_some_and(|snapshot| !snapshot.timeline.playing)
            && let Err(error) = self.request_step(direction == StepDirection::Forward, now)
        {
            self.last_message = Some(error.to_string());
        }
        self.flush_pending_relocation(now);
        self.flush_pending_playback_loop(now);
        true
    }

    fn reconcile_export(&mut self, request: &ReplayAnalysisRequest, receipt: ClipExportReceipt) {
        let ReplayOperation::ExportClip { range, mode, .. } = &request.operation else {
            self.last_message = Some(
                "The export result does not match the request. No export is marked successful."
                    .into(),
            );
            return;
        };
        if !receipt_matches_export(request, &receipt, &self.host.export_directory) {
            self.last_message = Some(
                "The export result does not match the selected clip. No export is marked successful."
                    .into(),
            );
            return;
        }
        self.last_message = Some(format!(
            "Exported {} [{}, {}) · {} · {} · {} · {}.",
            mode.label(),
            format_duration_us(u128::from(range.start_us)),
            format_duration_us(range.end_us_exclusive),
            ui_design::format_count(Some(receipt.events_written), CountUnit::Events),
            ui_design::format_count(Some(receipt.triggers_written), CountUnit::Triggers),
            ui_design::format_binary_bytes(Some(receipt.output_file_bytes)),
            receipt.output_path.display()
        ));
    }

    fn reconcile_applied(
        &mut self,
        operation: &ReplayOperation,
        snapshot: ReplayAnalysisSnapshot,
        temporal_state_reset: bool,
        now: Instant,
    ) -> bool {
        if let Err(error) = snapshot.validate() {
            self.last_message = Some(format!(
                "The replay state is invalid. The last valid state remains active: {error}"
            ));
            return false;
        }
        let Some((generation, previous)) = self.connected.as_ref() else {
            return false;
        };
        if snapshot.timeline.source_path != previous.timeline.source_path
            && !matches!(operation, ReplayOperation::RelocateSource { .. })
        {
            self.last_message = Some(
                "The replay result did not match the request. The last valid state remains active."
                    .into(),
            );
            return false;
        }
        if !operation.matches(&snapshot) {
            self.last_message = Some(
                "The replay result did not match the request. The last valid state remains active."
                    .into(),
            );
            return false;
        }
        if operation.requires_temporal_reset() && !temporal_state_reset {
            self.last_message = Some(
                "The replay change was not fully acknowledged. The last valid state remains active."
                    .into(),
            );
            return false;
        }
        let filters = snapshot.filters.clone();
        let generation = *generation;
        self.connected = Some((generation, snapshot));
        self.painted_cursor_us = None;
        if !matches!(
            operation,
            ReplayOperation::Seek { .. }
                | ReplayOperation::StepBackward { .. }
                | ReplayOperation::StepForward { .. }
        ) {
            self.seek_settle_target_us = None;
        }
        self.reset_playback_cursor_at(now);
        if matches!(
            operation,
            ReplayOperation::SetFilters { .. } | ReplayOperation::ResetFilters { .. }
        ) || !self.filters_dirty()
        {
            self.draft_filters = Some(filters);
        }
        self.last_message = None;
        true
    }

    fn queue_at(
        &mut self,
        operation: ReplayOperation,
        now: Instant,
    ) -> Result<ReplayRequestId, ReplayControllerError> {
        self.ensure_action_available()?;
        if self.request.is_blocking() {
            return Err(ReplayControllerError::RequestPending);
        }
        let (generation, snapshot) = self
            .connected
            .as_ref()
            .ok_or(ReplayControllerError::NoTimeline)?;
        let request_id = ReplayRequestId(
            self.next_request_id
                .checked_add(1)
                .ok_or(ReplayControllerError::RequestSequenceExhausted)?,
        );
        self.next_request_id = request_id.0;
        let input_path = match &operation {
            ReplayOperation::RelocateSource { path } => path.clone(),
            _ => snapshot.timeline.source_path.clone(),
        };
        let is_export = operation.is_export();
        let request = ReplayAnalysisRequest {
            generation: *generation,
            request_id,
            input_path,
            operation,
        };
        self.request.queue(request, now);
        if is_export {
            self.export_progress = Some(ClipExportProgress::default());
        }
        self.last_message = None;
        Ok(request_id)
    }

    pub fn request_deadline(&self) -> Option<Instant> {
        self.request.deadline()
    }

    pub fn expire_request_at(&mut self, now: Instant) -> bool {
        if let Some(message) = self.request.expire_export_cancel(now) {
            self.last_message = Some(message);
            return true;
        }
        let Some(message) = self.request.expire(now) else {
            return false;
        };
        self.export_progress = None;
        self.step_after_pause = None;
        self.seek_settle_target_us = None;
        self.last_message = Some(message);
        self.flush_pending_relocation(now);
        self.flush_pending_playback_loop(now);
        true
    }

    fn ensure_source_context(&self) -> Result<(), ReplayControllerError> {
        if self.host.source != Source::Replay {
            return Err(ReplayControllerError::ReplayOnly);
        }
        if self.host.live_session_active {
            return Err(ReplayControllerError::LiveSessionLocked);
        }
        if self.host.live_recording_active {
            return Err(ReplayControllerError::LiveRecordingLocked);
        }
        if !self.host.replay_session_active
            || self.host.source_generation.is_none()
            || self.host.replay_analysis_error.is_some()
        {
            return Err(ReplayControllerError::TransportUnavailable);
        }
        Ok(())
    }

    fn ensure_action_available(&self) -> Result<(), ReplayControllerError> {
        self.ensure_source_context()?;
        if self.connected.is_none() {
            return Err(ReplayControllerError::TransportUnavailable);
        }
        if self.request.is_blocking() {
            return Err(ReplayControllerError::RequestPending);
        }
        Ok(())
    }

    fn ensure_editable(&self) -> Result<(), ReplayControllerError> {
        self.ensure_action_available()?;
        Ok(())
    }
}
