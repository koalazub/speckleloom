use super::clip::ClipExportMode;
use super::controller::ReplayAnalysisController;
use super::filter::{
    FilterParameter, ReplayFilterField, ReplayFilterKind, ReplayFilterSpec, SpatialROIFilter,
};
#[cfg(test)]
use super::model::ReplayAnalysisRequest;
use super::model::{
    MAX_FILTER_COUNT, ReplayAnalysisProgressEvent, ReplayAnalysisResult, ReplayAnalysisSnapshot,
    ReplayControllerError, ReplayHostContext, ReplayParameterError, ReplayRate, ReplayRequestId,
    ReplaySessionGeneration, ReplayTransportGate, SEEK_LONG_US, SEEK_STEP_US,
};
#[cfg(test)]
use super::panel_view::rerun_short_reason;
use super::timeline::{
    RangeDrag, RangeDragMode, ScrollSeekCoalescer, ScrubScrollDelta, SensorTimeBounds,
    SensorTimeRange, TimelineTrackGeometry, format_editable_timecode, format_relative_time,
    parse_replay_timecode, scroll_scrub_target_us,
};
use crate::capture_protocol::Source;
use crate::context_text_input::{ContextTextInput, ContextTextInputEvent};
use crate::playback_shortcuts::{PlaybackAction, PlaybackShortcuts};
use crate::{backend_paths, context_text_input, native_event_job};
use gpui::{
    AppContext, Context, Entity, FocusHandle, Focusable, KeyDownEvent, ScrollDelta, ScrollEvent,
    ScrollHandle, Subscription, Window,
};
use prophesee_events::importer::SpatialRoi;
use std::{cell::Cell, path::PathBuf, rc::Rc, time::Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ReplayTimeUnit {
    #[default]
    Clock,
    Seconds,
    Milliseconds,
    Microseconds,
}

impl ReplayTimeUnit {
    pub(super) const ALL: [Self; 4] = [
        Self::Clock,
        Self::Seconds,
        Self::Milliseconds,
        Self::Microseconds,
    ];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Clock => "Clock",
            Self::Seconds => "s",
            Self::Milliseconds => "ms",
            Self::Microseconds => "µs",
        }
    }

    pub(super) fn element_id(self) -> &'static str {
        match self {
            Self::Clock => "replay-time-unit-clock",
            Self::Seconds => "replay-time-unit-seconds",
            Self::Milliseconds => "replay-time-unit-milliseconds",
            Self::Microseconds => "replay-time-unit-microseconds",
        }
    }

    pub(super) fn accessible_label(self) -> &'static str {
        match self {
            Self::Clock => "Clock: display time as a clock",
            Self::Seconds => "s: display time in seconds",
            Self::Milliseconds => "ms: display time in milliseconds",
            Self::Microseconds => "µs: display time in microseconds",
        }
    }

    pub(super) fn format(self, elapsed_us: u128) -> String {
        match self {
            Self::Clock => format_relative_time(elapsed_us),
            Self::Seconds => format!("{}.{:06} s", elapsed_us / 1_000_000, elapsed_us % 1_000_000),
            Self::Milliseconds => format!("{}.{:03} ms", elapsed_us / 1_000, elapsed_us % 1_000),
            Self::Microseconds => format!("{elapsed_us} µs"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PanelOverlay {
    None,
    TimeUnitMenu,
    SpeedMenu,
    FilterChoices,
    RerunDetails,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Disclosure {
    #[default]
    Collapsed,
    Expanded,
}

impl Disclosure {
    pub(super) fn is_open(self) -> bool {
        matches!(self, Self::Expanded)
    }

    pub(super) fn toggle(&mut self) {
        *self = match self {
            Self::Collapsed => Self::Expanded,
            Self::Expanded => Self::Collapsed,
        };
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum FilterDrawerState {
    #[default]
    Closed,
    Open,
}

impl FilterDrawerState {
    pub(super) fn is_open(self) -> bool {
        matches!(self, Self::Open)
    }

    pub(super) fn toggle(&mut self) {
        *self = match self {
            Self::Closed => Self::Open,
            Self::Open => Self::Closed,
        };
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum CursorAnimationFrame {
    #[default]
    Idle,
    Scheduled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PanelAction {
    SelectTimeUnit(ReplayTimeUnit),
    ToggleTimeUnitMenu,
    SelectRate(ReplayRate),
    ToggleSpeedMenu,
    TogglePlayback,
    StepBackward,
    StepForward,
    SetInPoint,
    SetOutPoint,
    ClearRange,
    AddFilter(ReplayFilterKind),
    SelectFilter(usize),
    CloseFilterEditor,
    RemoveFilter(usize),
    MoveFilterUp(usize),
    MoveFilterDown(usize),
    DisableFilter(usize),
    EnableFilter(usize),
    RemoveDisabledFilter(usize),
    TogglePolarityOn(usize),
    TogglePolarityOff(usize),
    ApplyFilters,
    ResetFilters,
    ToggleBypass,
    ToggleSecondaryTools,
    ToggleFilterDrawer,
    ToggleFilterChoices,
    SelectExportMode(ClipExportMode),
    ExportClip,
    CancelExport,
    AnalyzeNativeReplay,
    InspectSelectedReplay,
    ToggleRerunLink,
    ToggleRerunDetails,
    ExportNativeReplay,
    CancelNativeJob,
}

enum PanelOutcome {
    Local,
    Request(Result<ReplayRequestId, ReplayControllerError>),
    Draft(Result<(), ReplayControllerError>),
    Cancel(Result<(), ReplayControllerError>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DisabledFilter {
    pub(super) spec: ReplayFilterSpec,
    pub(super) position: usize,
}

#[derive(Clone, Debug)]
pub(super) struct FilterEditSession {
    pub(super) field: ReplayFilterField,
    pub(super) buffer: String,
}

pub(super) struct TimeEditSession {
    pub(super) input: Entity<ContextTextInput>,
    pub(super) error: Option<String>,
    _subscription: Subscription,
}

#[derive(Default)]
pub(super) enum EditSession {
    #[default]
    None,
    Filter(FilterEditSession),
    Time(TimeEditSession),
}

struct RequestDeadline {
    at: Instant,
    _task: gpui::Task<()>,
}

pub struct ReplayAnalysisPanel {
    pub(super) controller: ReplayAnalysisController,
    supervisor: Option<crate::process_supervisor::Supervisor>,
    pub(super) track_geometry: Rc<Cell<TimelineTrackGeometry>>,
    pub(super) track_bounds: Rc<Cell<Option<[f32; 4]>>>,
    pub(super) focus_handle: FocusHandle,
    pub(super) time_display_focus: FocusHandle,
    pub(super) export_mode: ClipExportMode,
    pub(super) time_unit: ReplayTimeUnit,
    pub(super) time_unit_focus: [FocusHandle; 4],
    edit_session: EditSession,
    pub(super) scroll_seek: ScrollSeekCoalescer,
    pub(super) native_source_path: Option<PathBuf>,
    pub(super) native_event_job: native_event_job::NativeEventJobManager,
    pub(super) native_event_job_snapshot: native_event_job::NativeEventJobSnapshot,
    _native_event_job_task: Option<gpui::Task<()>>,
    pub(super) rerun_link: crate::rerun_link::PlaybackLink,
    _rerun_link_task: gpui::Task<()>,
    pub(super) selected_filter: Option<usize>,
    pub(super) disabled_filters: Vec<DisabledFilter>,
    pub(super) filter_scroll: ScrollHandle,
    pub(super) filter_row_focus: [FocusHandle; MAX_FILTER_COUNT],
    pub(super) filter_field_focus: [FocusHandle; FilterParameter::COUNT],
    pub(super) edit_focus: FocusHandle,
    pub(super) secondary_tools: Disclosure,
    pub(super) filter_drawer: FilterDrawerState,
    pub(super) overlay: PanelOverlay,
    cursor_animation_frame: CursorAnimationFrame,
    request_deadline: Option<RequestDeadline>,
    pub(super) playback_shortcuts: PlaybackShortcuts,
    pub(super) range_drag: Option<RangeDrag>,
    pub(super) message: Option<String>,
    pub(super) developer_mode: bool,
}

impl ReplayAnalysisPanel {
    pub fn new(cx: &mut Context<'_, Self>) -> Self {
        Self::with_rerun_application(cx, backend_paths::rerun_app())
    }

    fn with_rerun_application(cx: &mut Context<'_, Self>, rerun_application: PathBuf) -> Self {
        context_text_input::init(cx);
        let rerun_link = crate::rerun_link::PlaybackLink::new();
        let subscription = rerun_link.subscribe();
        let rerun_link_task = cx.spawn(async move |this, cx| {
            while subscription.changed().await {
                if let Err(error) = this.update(cx, |_, cx| cx.notify()) {
                    crate::shell::report_detached_ui_update(
                        "replay playback link update",
                        error,
                    );
                    return;
                }
            }
        });
        Self {
            controller: ReplayAnalysisController::default(),
            supervisor: None,
            track_geometry: Rc::new(Cell::new(TimelineTrackGeometry::default())),
            track_bounds: Rc::new(Cell::new(None)),
            focus_handle: cx.focus_handle(),
            time_display_focus: cx.focus_handle().tab_index(0).tab_stop(true),
            export_mode: ClipExportMode::OriginalEvents,
            time_unit: ReplayTimeUnit::default(),
            time_unit_focus: std::array::from_fn(|_| cx.focus_handle()),
            edit_session: EditSession::None,
            scroll_seek: ScrollSeekCoalescer::default(),
            native_source_path: None,
            native_event_job: native_event_job::NativeEventJobManager::with_rerun_viewer(
                rerun_application,
            ),
            native_event_job_snapshot: native_event_job::NativeEventJobSnapshot::default(),
            _native_event_job_task: None,
            rerun_link,
            _rerun_link_task: rerun_link_task,
            selected_filter: None,
            disabled_filters: Vec::new(),
            filter_scroll: ScrollHandle::new(),
            filter_row_focus: std::array::from_fn(|_| cx.focus_handle()),
            filter_field_focus: std::array::from_fn(|_| cx.focus_handle()),
            edit_focus: cx.focus_handle(),
            secondary_tools: Disclosure::Collapsed,
            filter_drawer: FilterDrawerState::Closed,
            overlay: PanelOverlay::None,
            cursor_animation_frame: CursorAnimationFrame::Idle,
            request_deadline: None,
            playback_shortcuts: PlaybackShortcuts::default(),
            range_drag: None,
            message: None,
            developer_mode: false,
        }
    }

    #[cfg(test)]
    pub fn new_with_rerun_application(
        cx: &mut Context<'_, Self>,
        rerun_application: PathBuf,
    ) -> Self {
        Self::with_rerun_application(cx, rerun_application)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn controller(&self) -> &ReplayAnalysisController {
        &self.controller
    }

    pub(super) fn editing_filter(&self) -> Option<ReplayFilterField> {
        match &self.edit_session {
            EditSession::Filter(session) => Some(session.field),
            EditSession::None | EditSession::Time(_) => None,
        }
    }

    pub(super) fn filter_edit_buffer(&self) -> Option<&str> {
        match &self.edit_session {
            EditSession::Filter(session) => Some(session.buffer.as_str()),
            EditSession::None | EditSession::Time(_) => None,
        }
    }

    pub(super) fn time_edit_session(&self) -> Option<&TimeEditSession> {
        match &self.edit_session {
            EditSession::Time(session) => Some(session),
            EditSession::None | EditSession::Filter(_) => None,
        }
    }

    fn filter_edit_session(&self) -> Option<&FilterEditSession> {
        match &self.edit_session {
            EditSession::Filter(session) => Some(session),
            EditSession::None | EditSession::Time(_) => None,
        }
    }

    fn clear_filter_edit(&mut self) {
        if matches!(&self.edit_session, EditSession::Filter(_)) {
            self.edit_session = EditSession::None;
        }
    }

    pub(super) fn overlay_is(&self, overlay: PanelOverlay) -> bool {
        self.overlay == overlay
    }

    fn toggle_overlay(&mut self, overlay: PanelOverlay) {
        self.overlay = if self.overlay == overlay {
            PanelOverlay::None
        } else {
            overlay
        };
    }

    pub fn playback_draft(&self) -> (Option<u64>, Option<u128>) {
        self.controller.snapshot().map_or((None, None), |snapshot| {
            (
                snapshot.timeline.playback.in_point_us(),
                snapshot.timeline.playback.out_point_us_exclusive(),
            )
        })
    }

    pub fn effective_playback_loop(&self) -> Option<bool> {
        self.controller.effective_playback_loop()
    }

    pub fn request_playback_loop(&mut self, enabled: bool, cx: &mut Context<'_, Self>) {
        match self.controller.request_set_playback_loop(enabled) {
            Ok(Some(_)) => {
                if let Some(supervisor) = self.supervisor.clone() {
                    self.dispatch_requests(&supervisor, cx);
                }
            }
            Ok(None) | Err(ReplayControllerError::TransportUnavailable) => {
                cx.notify();
            }
            Err(error) => {
                self.message = Some(error.to_string());
                cx.notify();
            }
        }
    }

    pub(crate) fn text_entry_active(&self) -> bool {
        matches!(
            &self.edit_session,
            EditSession::Filter(_) | EditSession::Time(_)
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn observed_track_bounds(&self) -> Option<[f32; 4]> {
        self.track_bounds.get()
    }

    fn schedule_cursor_animation(
        &mut self,
        animating: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if !animating || self.cursor_animation_frame == CursorAnimationFrame::Scheduled {
            return;
        }
        self.cursor_animation_frame = CursorAnimationFrame::Scheduled;
        let panel = cx.weak_entity();
        window.on_next_frame(move |_, cx| {
            if let Err(error) = panel.update(cx, |panel, cx| {
                panel.cursor_animation_frame = CursorAnimationFrame::Idle;
                cx.notify();
            }) {
                crate::shell::report_detached_ui_update(
                    "replay cursor animation update",
                    error,
                );
            }
        });
    }

    pub fn set_supervisor(&mut self, supervisor: crate::process_supervisor::Supervisor) {
        self.supervisor = Some(supervisor);
    }

    pub fn set_playback_shortcuts(
        &mut self,
        shortcuts: PlaybackShortcuts,
        cx: &mut Context<'_, Self>,
    ) {
        if self.playback_shortcuts != shortcuts {
            self.playback_shortcuts = shortcuts;
            cx.notify();
        }
    }

    pub fn native_jobs(&self) -> native_event_job::NativeEventJobManager {
        self.native_event_job.clone()
    }

    pub fn set_native_source_path(
        &mut self,
        source_path: Option<PathBuf>,
        cx: &mut Context<'_, Self>,
    ) {
        if self.native_source_path != source_path {
            self.rerun_link.configure(None);
            if self.native_event_job.snapshot().status.is_active()
                && let Err(error) = self.native_event_job.cancel()
            {
                self.message = Some(format!("Native event job cancellation failed: {error}"));
            }
            self.native_source_path = source_path;
            cx.notify();
        }
    }

    pub fn relocate_source(&mut self, path: PathBuf, cx: &mut Context<'_, Self>) {
        let changed = self.native_source_path.as_ref() != Some(&path);
        self.set_native_source_path(Some(path.clone()), cx);
        if !changed || self.connected_generation().is_none() {
            return;
        }
        let canonical = match std::fs::canonicalize(&path) {
            Ok(canonical) => canonical,
            Err(error) => {
                self.message = Some(format!(
                    "Couldn't resolve the relocated replay source {}: {error}",
                    path.display()
                ));
                cx.notify();
                return;
            }
        };
        match self.controller.request_source_relocation(canonical) {
            Ok(_) => {
                self.message = self.controller.last_message().map(str::to_owned);
                self.dispatch_with_supervisor(cx);
                cx.notify();
            }
            Err(ReplayControllerError::TransportUnavailable) => {}
            Err(error) => {
                self.message = Some(error.to_string());
                cx.notify();
            }
        }
    }

    pub fn export_active(&self) -> bool {
        self.controller.export_progress().is_some() || self.controller.can_cancel_export()
    }

    pub fn connected_generation(&self) -> Option<ReplaySessionGeneration> {
        self.controller
            .connected
            .as_ref()
            .map(|(generation, _)| *generation)
    }

    pub fn dispatch_requests(
        &mut self,
        supervisor: &crate::process_supervisor::Supervisor,
        cx: &mut Context<'_, Self>,
    ) {
        if self.controller.expire_request_at(Instant::now()) {
            self.scroll_seek.settle();
            self.message = self.controller.last_message().map(str::to_owned);
            cx.notify();
        }
        self.advance_scroll_seek(cx);
        let mut changed = false;
        loop {
            let requests = self.controller.take_requests();
            let cancellations = self.controller.take_export_cancel_requests();
            if requests.is_empty() && cancellations.is_empty() {
                break;
            }
            changed = true;
            for request in requests {
                let generation = request.generation;
                let request_id = request.request_id;
                match supervisor.submit_replay_analysis_request(request) {
                    Ok(()) => {
                        self.controller.mark_dispatched(generation, request_id);
                    }
                    Err(message) => {
                        self.controller
                            .reject_queued_request(generation, request_id, message);
                        self.scroll_seek.settle();
                    }
                }
            }
            for request in cancellations {
                let generation = request.generation;
                let request_id = request.export_request_id;
                if let Err(message) = supervisor.cancel_replay_export(request) {
                    self.controller
                        .cancel_delivery_failed(generation, request_id, message);
                }
            }
            if !self.advance_scroll_seek(cx) {
                break;
            }
        }
        if changed {
            self.message = self.controller.last_message().map(str::to_owned);
            cx.notify();
        }
        self.arm_request_deadline(cx);
    }

    fn arm_request_deadline(&mut self, cx: &mut Context<'_, Self>) {
        let deadline = self.controller.request_deadline();
        if self
            .request_deadline
            .as_ref()
            .map(|request_deadline| request_deadline.at)
            == deadline
        {
            return;
        }
        self.request_deadline = None;
        let Some(at) = deadline else {
            return;
        };
        let delay = at.saturating_duration_since(Instant::now());
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            if let Err(error) = this.update(cx, |panel, cx| {
                panel.expire_request_at(Instant::now(), cx);
                panel.arm_request_deadline(cx);
            }) {
                crate::shell::report_detached_ui_update(
                    "replay request deadline update",
                    error,
                );
            }
        });
        self.request_deadline = Some(RequestDeadline { at, _task: task });
    }

    pub fn expire_request_at(&mut self, now: Instant, cx: &mut Context<'_, Self>) -> bool {
        if self.controller.expire_request_at(now) {
            self.scroll_seek.settle();
            self.message = self.controller.last_message().map(str::to_owned);
            cx.notify();
            true
        } else {
            false
        }
    }

    fn dispatch_with_supervisor(&mut self, cx: &mut Context<'_, Self>) {
        self.advance_scroll_seek(cx);
        if let Some(supervisor) = self.supervisor.clone() {
            self.dispatch_requests(&supervisor, cx);
        }
    }

    pub fn set_developer_mode(&mut self, enabled: bool, cx: &mut Context<'_, Self>) {
        if self.developer_mode != enabled {
            self.developer_mode = enabled;
            cx.notify();
        }
    }

    pub fn set_host_context(&mut self, host: ReplayHostContext, cx: &mut Context<'_, Self>) {
        if self.controller.host_context() != host {
            if host.source != Source::Replay || !host.replay_session_active {
                self.rerun_link.configure(None);
            }
            let cancellation_error = if (host.source != Source::Replay
                || !host.replay_session_active)
                && self.native_event_job.snapshot().status.is_active()
            {
                match self.native_event_job.cancel() {
                    Ok(_) => None,
                    Err(error) => Some(format!("Native event job cancellation failed: {error}")),
                }
            } else {
                None
            };
            self.controller.set_host_context(host);
            self.edit_session = EditSession::None;
            self.selected_filter = None;
            self.disabled_filters.clear();
            self.secondary_tools = Disclosure::Collapsed;
            self.filter_drawer = FilterDrawerState::Closed;
            self.overlay = PanelOverlay::None;
            self.scroll_seek.clear();
            self.message = cancellation_error;
            cx.notify();
        }
    }

    pub(super) fn native_export_enabled(&self) -> bool {
        if self.controller.host.source != Source::Replay
            || self.controller.host.recording_active
            || self.controller.host.export_directory.as_os_str().is_empty()
            || !self.native_event_job.can_start()
        {
            return false;
        }
        let Some(source) = self
            .native_source_path
            .as_ref()
            .filter(|source| !source.as_os_str().is_empty())
        else {
            return false;
        };
        self.native_event_job
            .preflight(native_event_job::NativeEventJobKind::ExportArrays, source)
            .is_ok()
    }

    #[cfg(test)]
    pub(super) fn native_job_enabled(&self) -> bool {
        if self.controller.host.source != Source::Replay || self.controller.host.recording_active {
            return false;
        }
        let Some(source) = self
            .native_source_path
            .as_ref()
            .filter(|source| !source.as_os_str().is_empty())
        else {
            return false;
        };
        self.native_event_job
            .preflight(
                native_event_job::NativeEventJobKind::AnalyzeRerun {
                    start_us: 0,
                    roi: None,
                },
                source,
            )
            .is_ok()
    }

    pub(super) fn rerun_unavailable_reason(&self) -> Option<String> {
        if self.controller.host.source != Source::Replay {
            return Some("Switch to Replay and open a recording to inspect it in Rerun.".into());
        }
        if self.controller.host.recording_active {
            return Some("Stop recording before opening Rerun.".into());
        }
        let Some(source) = self
            .native_source_path
            .as_ref()
            .filter(|source| !source.as_os_str().is_empty())
        else {
            return Some("Open a validated replay recording to inspect it in Rerun.".into());
        };
        self.native_event_job
            .preflight(
                native_event_job::NativeEventJobKind::AnalyzeRerun {
                    start_us: 0,
                    roi: None,
                },
                source,
            )
            .err()
    }

    #[cfg(test)]
    pub(super) fn rerun_unavailable_short_reason(&self) -> Option<&'static str> {
        self.rerun_unavailable_reason()
            .as_deref()
            .map(rerun_short_reason)
    }

    pub(super) fn rerun_link_unavailable_reason(&self) -> Option<&'static str> {
        if self.native_event_job_snapshot.viewer_endpoint.is_none() {
            return Some("Link Playback needs an open Rerun viewer.");
        }
        if self.controller.snapshot().is_none() {
            return Some("Link Playback needs a replay timeline.");
        }
        None
    }

    pub(super) fn rerun_hint_text_for(&self, rerun_available: bool) -> Option<String> {
        if !rerun_available {
            return None;
        }
        let has_selection = match self.controller.snapshot() {
            Some(snapshot) => match snapshot.timeline.selection() {
                Ok(selection) => selection.is_some(),
                Err(_) => false,
            },
            None => false,
        };
        let mut hints = Vec::new();
        if !has_selection {
            hints.push("Open Selection needs in and out points.");
        }
        if !self.rerun_link.enabled() && self.rerun_link_unavailable_reason().is_some() {
            hints.push("Link Playback needs an open Rerun viewer.");
        }
        (!hints.is_empty()).then(|| hints.join(" "))
    }

    #[cfg(test)]
    pub(super) fn rerun_hint_text(&self) -> Option<String> {
        self.rerun_hint_text_for(self.rerun_unavailable_reason().is_none())
    }

    pub(super) fn selected_filter_index(&self) -> Option<usize> {
        let count = self.controller.draft_filters()?.filters.len();
        self.selected_filter.filter(|index| *index < count)
    }

    fn select_filter(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        self.selected_filter = Some(index);
        self.clear_filter_edit();
        self.filter_scroll.scroll_to_item(index);
        self.message = Some("Edit its parameters, then apply the draft.".into());
        cx.notify();
    }

    fn close_filter_editor(&mut self, cx: &mut Context<'_, Self>) {
        self.selected_filter = None;
        self.clear_filter_edit();
        cx.notify();
    }

    fn disable_filter(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        let Some(spec) = self
            .controller
            .draft_filters()
            .and_then(|filters| filters.filters.get(index))
            .cloned()
        else {
            self.message = Some("The selected filter is no longer in the chain.".into());
            cx.notify();
            return;
        };
        match self.controller.remove_filter(index) {
            Ok(()) => {
                let kind = spec.kind();
                self.disabled_filters.push(DisabledFilter {
                    spec,
                    position: index,
                });
                if self.selected_filter == Some(index) {
                    self.selected_filter = None;
                } else if self
                    .selected_filter
                    .is_some_and(|selected| selected > index)
                {
                    self.selected_filter = self.selected_filter.map(|selected| selected - 1);
                }
                self.clear_filter_edit();
                let still_applied = self.controller.snapshot().is_some_and(|snapshot| {
                    snapshot
                        .filters
                        .filters
                        .iter()
                        .any(|filter| filter.kind() == kind)
                });
                self.message = Some(if still_applied {
                    format!(
                        "{} turned off in the draft. Applied filters stay active until you apply.",
                        kind.label()
                    )
                } else {
                    format!("{} turned off. Turn it on to restore it.", kind.label())
                });
            }
            Err(error) => self.message = Some(error.to_string()),
        }
        cx.notify();
    }

    fn enable_filter(&mut self, disabled_index: usize, cx: &mut Context<'_, Self>) {
        let Some(disabled) = self.disabled_filters.get(disabled_index).cloned() else {
            self.message = Some("That turned-off filter no longer exists.".into());
            cx.notify();
            return;
        };
        let Some(filters) = self.controller.draft_filters().cloned() else {
            self.message = Some("Filter draft unavailable.".into());
            cx.notify();
            return;
        };
        if filters.filters.len() >= MAX_FILTER_COUNT {
            self.message = Some(format!(
                "The chain has {MAX_FILTER_COUNT} filters. Turn one off first."
            ));
            cx.notify();
            return;
        }
        if filters
            .filters
            .iter()
            .any(|filter| filter.kind() == disabled.spec.kind())
        {
            self.message = Some(format!(
                "{} is already in the draft chain.",
                disabled.spec.kind().label()
            ));
            cx.notify();
            return;
        }
        let mut chain = filters;
        let position = disabled.position.min(chain.filters.len());
        chain.filters.insert(position, disabled.spec.clone());
        match self.controller.replace_draft_filters(chain) {
            Ok(()) => {
                self.disabled_filters.remove(disabled_index);
                self.select_filter(position, cx);
                self.message = Some(format!(
                    "{} added to the draft. Apply Filters to use it.",
                    disabled.spec.kind().label()
                ));
            }
            Err(error) => self.message = Some(error.to_string()),
        }
        cx.notify();
    }

    fn remove_disabled_filter(&mut self, disabled_index: usize, cx: &mut Context<'_, Self>) {
        if disabled_index >= self.disabled_filters.len() {
            self.message = Some("That turned-off filter no longer exists.".into());
            cx.notify();
            return;
        }
        let disabled = self.disabled_filters.remove(disabled_index);
        self.message = Some(format!("{} removed.", disabled.spec.kind().label()));
        cx.notify();
    }

    pub(super) fn has_filter_room(&self) -> bool {
        self.controller
            .draft_filters()
            .is_some_and(|filters| filters.filters.len() < MAX_FILTER_COUNT)
    }

    pub(super) fn filter_kind_available(&self, kind: ReplayFilterKind) -> bool {
        self.controller
            .draft_filters()
            .is_some_and(|filters| !filters.filters.iter().any(|filter| filter.kind() == kind))
    }

    pub(super) fn rerun_status_label(&self) -> &'static str {
        use crate::rerun_link::LinkStatus;
        use native_event_job::{NativeEventJobKind, NativeEventJobStatus};

        match self.rerun_link.status() {
            LinkStatus::Connecting => return "Linking…",
            LinkStatus::Following { .. } => return "Linked to Capture",
            LinkStatus::Waiting(_) => return "Link waiting",
            LinkStatus::Independent => {}
        }
        if self.native_event_job_snapshot.kind == Some(NativeEventJobKind::ExportArrays) {
            return "Independent";
        }
        match self.native_event_job_snapshot.status {
            NativeEventJobStatus::Idle => "Not opened",
            NativeEventJobStatus::Starting | NativeEventJobStatus::Running { .. } => "Opening…",
            NativeEventJobStatus::CancelRequested => "Cancelling…",
            NativeEventJobStatus::Completed { .. } => "Opened · Independent",
            NativeEventJobStatus::Cancelled { .. } => "Cancelled",
            NativeEventJobStatus::Failed { .. } => "Could not open",
        }
    }

    fn start_native_job(
        &mut self,
        kind: native_event_job::NativeEventJobKind,
        cx: &mut Context<'_, Self>,
    ) {
        let host = self.controller.host_context();
        if host.source != Source::Replay {
            self.message = Some(
                "Select a recorded MCAP source first. Capture playback need not be running.".into(),
            );
            cx.notify();
            return;
        }
        if host.recording_active {
            self.message =
                Some("Stop recording before opening Rerun or exporting event arrays.".into());
            cx.notify();
            return;
        }
        let Some(source) = self.native_source_path.clone() else {
            self.message = Some("No validated replay MCAP is selected for Rerun or export.".into());
            cx.notify();
            return;
        };
        if source.as_os_str().is_empty() {
            self.message = Some("No validated replay MCAP is selected for Rerun or export.".into());
            cx.notify();
            return;
        }
        if kind == native_event_job::NativeEventJobKind::ExportArrays
            && host.export_directory.as_os_str().is_empty()
        {
            self.message = Some(
                "Choose an export destination in Settings before exporting event arrays.".into(),
            );
            cx.notify();
            return;
        }
        let destination = match kind {
            native_event_job::NativeEventJobKind::AnalyzeRerun { .. }
            | native_event_job::NativeEventJobKind::InspectInterval { .. } => None,
            native_event_job::NativeEventJobKind::ExportArrays => {
                match native_event_job::export_output_path(&source, &host.export_directory) {
                    Ok(destination) => Some(destination),
                    Err(error) => {
                        self.message = Some(error);
                        cx.notify();
                        return;
                    }
                }
            }
        };
        let manager = self.native_event_job.clone();
        let mut subscription = manager.subscribe();
        match manager.start(
            backend_paths::native_events_cli(),
            kind,
            source,
            destination,
        ) {
            Ok(_) => {
                self.rerun_link.configure(None);
                self.native_event_job_snapshot = self.native_event_job.snapshot();
                self.message = None;
                self._native_event_job_task = Some(cx.spawn(async move |this, cx| {
                    while subscription.changed().await {
                        let snapshot = manager.snapshot();
                        let terminal = !snapshot.status.is_active();
                        if let Err(error) = this.update(cx, |panel, cx| {
                            panel.native_event_job_snapshot = snapshot;
                            cx.notify();
                        }) {
                            if let Err(cancel_error) = manager.cancel() {
                                eprintln!(
                                    "native event job cancellation after detached panel failed: {cancel_error}"
                                );
                            }
                            crate::shell::report_detached_ui_update(
                                "native event job status update",
                                error,
                            );
                            break;
                        }
                        if terminal {
                            break;
                        }
                    }
                }));
            }
            Err(error) => self.message = Some(error),
        }
        cx.notify();
    }

    fn cancel_native_job(&mut self, cx: &mut Context<'_, Self>) {
        match self.native_event_job.cancel() {
            Ok(true) => {
                self.native_event_job_snapshot = self.native_event_job.snapshot();
                self.message = Some("Cancelling; waiting for the event job to clean up.".into());
            }
            Ok(false) => self.message = Some("No event job is running.".into()),
            Err(error) => self.message = Some(error),
        }
        cx.notify();
    }

    #[cfg(test)]
    pub fn accept_timeline(
        &mut self,
        generation: ReplaySessionGeneration,
        snapshot: ReplayAnalysisSnapshot,
        cx: &mut Context<'_, Self>,
    ) -> Result<bool, ReplayControllerError> {
        let result = self.controller.accept_timeline(generation, snapshot);
        if result.is_ok() {
            if matches!(&self.edit_session, EditSession::Time(_)) {
                self.edit_session = EditSession::None;
            }
            self.scroll_seek.clear();
            self.sync_rerun_clock();
            self.message = None;
            cx.notify();
        }
        result
    }

    pub fn accept_timeline_for_source(
        &mut self,
        source_generation: u64,
        generation: ReplaySessionGeneration,
        snapshot: ReplayAnalysisSnapshot,
        cx: &mut Context<'_, Self>,
    ) -> Result<bool, ReplayControllerError> {
        let result =
            self.controller
                .accept_timeline_for_source(source_generation, generation, snapshot);
        if result.as_ref().is_ok_and(|accepted| *accepted) {
            if matches!(&self.edit_session, EditSession::Time(_)) {
                self.edit_session = EditSession::None;
            }
            self.scroll_seek.clear();
            self.sync_rerun_clock();
            self.message = None;
            cx.notify();
        }
        result
    }

    #[cfg(test)]
    pub fn take_requests(&mut self) -> Vec<ReplayAnalysisRequest> {
        self.controller.take_requests()
    }

    pub fn receive_progress(
        &mut self,
        event: ReplayAnalysisProgressEvent,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        let received = self.controller.receive_progress(event);
        if received {
            self.message = self.controller.last_message().map(str::to_owned);
            self.arm_request_deadline(cx);
            cx.notify();
        }
        received
    }

    #[cfg(test)]
    pub fn receive_result(
        &mut self,
        result: ReplayAnalysisResult,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        self.receive_result_with_preview(result, None, cx)
    }

    pub fn receive_result_with_preview(
        &mut self,
        result: ReplayAnalysisResult,
        preview_sequence: Option<u64>,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        let accepted = self
            .controller
            .receive_result_with_preview(result, preview_sequence);
        if accepted {
            self.scroll_seek.settle();
            self.message = self.controller.last_message().map(str::to_owned);
            self.dispatch_with_supervisor(cx);
            self.sync_rerun_clock();
            cx.notify();
        }
        accepted
    }

    pub fn preview_frame_painted(
        &mut self,
        sequence: u64,
        sensor_time_us: u64,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        let playing = self
            .controller
            .snapshot()
            .is_some_and(|snapshot| snapshot.timeline.playing);
        self.rerun_link.submit(sensor_time_us, playing);
        let acknowledged = self
            .controller
            .preview_frame_painted(sequence, sensor_time_us);
        if acknowledged {
            self.message = self.controller.last_message().map(str::to_owned);
            self.dispatch_with_supervisor(cx);
            cx.notify();
        }
        acknowledged
    }

    fn sync_rerun_clock(&self) {
        if let Some(snapshot) = self.controller.snapshot() {
            self.rerun_link
                .submit(snapshot.timeline.cursor_us, snapshot.timeline.playing);
        }
    }

    pub(crate) fn request_set_in_point(&mut self, cx: &mut Context<'_, Self>) {
        self.activate(PanelAction::SetInPoint, cx);
    }

    pub(crate) fn request_set_out_point(&mut self, cx: &mut Context<'_, Self>) {
        self.activate(PanelAction::SetOutPoint, cx);
    }

    pub(crate) fn request_clear_range(&mut self, cx: &mut Context<'_, Self>) {
        self.activate(PanelAction::ClearRange, cx);
    }

    pub(crate) fn active_spatial_roi_filter(&self) -> Option<SpatialROIFilter> {
        let chain = self
            .controller
            .draft_filters()
            .or_else(|| self.controller.snapshot().map(|snapshot| &snapshot.filters))?;
        chain.filters.iter().find_map(|spec| match spec {
            ReplayFilterSpec::SpatialRoi(roi) => Some(*roi),
            _ => None,
        })
    }

    pub(crate) fn active_spatial_roi(&self) -> Option<SpatialRoi> {
        let filter = self.active_spatial_roi_filter()?;
        if let Some(geometry) = self
            .controller
            .snapshot()
            .map(|snapshot| snapshot.timeline.geometry)
            && filter.x_min == 0
            && filter.y_min == 0
            && filter.x_max_exclusive >= geometry.width()
            && filter.y_max_exclusive >= geometry.height()
        {
            return None;
        }
        let x_min = match u16::try_from(filter.x_min) {
            Ok(value) => value,
            Err(_) => return None,
        };
        let y_min = match u16::try_from(filter.y_min) {
            Ok(value) => value,
            Err(_) => return None,
        };
        let x_max_exclusive = match u16::try_from(filter.x_max_exclusive) {
            Ok(value) => value,
            Err(_) => return None,
        };
        let y_max_exclusive = match u16::try_from(filter.y_max_exclusive) {
            Ok(value) => value,
            Err(_) => return None,
        };
        match SpatialRoi::new(x_min, y_min, x_max_exclusive, y_max_exclusive) {
            Ok(roi) => Some(roi),
            Err(_) => None,
        }
    }

    pub(crate) fn set_spatial_roi(&mut self, roi: SpatialROIFilter, cx: &mut Context<'_, Self>) {
        let (range, geometry) = {
            let Some(snapshot) = self.controller.snapshot() else {
                return;
            };
            (
                snapshot.timeline.sensor_time_range.as_exclusive_range(),
                snapshot.timeline.geometry,
            )
        };
        let mut chain = self
            .controller
            .draft_filters()
            .cloned()
            .or_else(|| {
                self.controller
                    .snapshot()
                    .map(|snapshot| snapshot.filters.clone())
            })
            .unwrap_or_default();
        let summary = format!(
            "Spatial ROI set to X [{}, {}) · Y [{}, {}) px — click Open in Rerun to inspect this patch.",
            roi.x_min, roi.x_max_exclusive, roi.y_min, roi.y_max_exclusive
        );
        let roi_index = if let Some((index, existing)) = chain
            .filters
            .iter_mut()
            .enumerate()
            .find_map(|(index, spec)| match spec {
                ReplayFilterSpec::SpatialRoi(current) => Some((index, current)),
                _ => None,
            }) {
            *existing = roi;
            index
        } else {
            chain.filters.push(ReplayFilterSpec::SpatialRoi(roi));
            chain.filters.len() - 1
        };
        if let Err(error) = chain.validate(range, geometry) {
            self.message = Some(error.to_string());
            cx.notify();
            return;
        }
        match self.controller.replace_draft_filters(chain) {
            Ok(()) => {
                self.select_filter(roi_index, cx);
                self.message = Some(summary);
            }
            Err(error) => {
                self.message = Some(error.to_string());
            }
        }
        cx.notify();
    }

    pub(super) fn activate(&mut self, action: PanelAction, cx: &mut Context<'_, Self>) {
        match self.dispatch(action, cx) {
            PanelOutcome::Local => {}
            outcome => {
                let message = match outcome {
                    PanelOutcome::Request(Ok(_)) | PanelOutcome::Cancel(Ok(())) => {
                        self.controller.last_message().map(str::to_owned)
                    }
                    PanelOutcome::Request(Err(error)) | PanelOutcome::Cancel(Err(error)) => {
                        Some(error.to_string())
                    }
                    PanelOutcome::Draft(Ok(())) => {
                        Some("Filter draft changed. Apply Filters to use it.".into())
                    }
                    PanelOutcome::Draft(Err(error)) => Some(error.to_string()),
                    PanelOutcome::Local => None,
                };
                self.message = message;
                self.dispatch_with_supervisor(cx);
                cx.notify();
            }
        }
    }

    fn dispatch(&mut self, action: PanelAction, cx: &mut Context<'_, Self>) -> PanelOutcome {
        match action {
            PanelAction::AnalyzeNativeReplay => {
                let roi = self.active_spatial_roi();
                let selection = match self.controller.snapshot() {
                    Some(snapshot) => snapshot.timeline.selection(),
                    None => Ok(None),
                };
                let kind = match selection {
                    Ok(Some(range)) => native_event_job::NativeEventJobKind::InspectInterval {
                        start_us: range.start_us,
                        end_us_exclusive: range.end_us_exclusive,
                        roi,
                    },
                    Ok(None) => native_event_job::NativeEventJobKind::AnalyzeRerun { start_us: 0, roi },
                    Err(error) => {
                        self.message = Some(error.to_string());
                        cx.notify();
                        return PanelOutcome::Local;
                    }
                };
                self.start_native_job(kind, cx);
                PanelOutcome::Local
            }
            PanelAction::InspectSelectedReplay => {
                let selection = match self.controller.snapshot() {
                    Some(snapshot) => snapshot.timeline.selection(),
                    None => Ok(None),
                };
                match selection {
                    Ok(Some(range)) => {
                        self.start_native_job(
                            native_event_job::NativeEventJobKind::InspectInterval {
                                start_us: range.start_us,
                                end_us_exclusive: range.end_us_exclusive,
                                roi: self.active_spatial_roi(),
                            },
                            cx,
                        );
                    }
                    Ok(None) => {
                        self.message = Some("Select a time range first.".into());
                        cx.notify();
                    }
                    Err(error) => {
                        self.message = Some(error.to_string());
                        cx.notify();
                    }
                }
                PanelOutcome::Local
            }
            PanelAction::ToggleRerunLink => {
                if self.rerun_link.enabled() {
                    self.rerun_link.configure(None);
                } else if let (Some(source), Some(endpoint)) = (
                    self.native_source_path.clone(),
                    self.native_event_job_snapshot.viewer_endpoint.clone(),
                ) {
                    self.rerun_link.configure(Some((source, endpoint)));
                    self.sync_rerun_clock();
                }
                cx.notify();
                PanelOutcome::Local
            }
            PanelAction::ToggleRerunDetails => {
                self.toggle_overlay(PanelOverlay::RerunDetails);
                cx.notify();
                PanelOutcome::Local
            }
            PanelAction::ExportNativeReplay => {
                self.start_native_job(native_event_job::NativeEventJobKind::ExportArrays, cx);
                PanelOutcome::Local
            }
            PanelAction::CancelNativeJob => {
                self.cancel_native_job(cx);
                PanelOutcome::Local
            }
            PanelAction::AddFilter(kind) => {
                if let Some(disabled_index) = self
                    .disabled_filters
                    .iter()
                    .position(|disabled| disabled.spec.kind() == kind)
                {
                    self.enable_filter(disabled_index, cx);
                    return PanelOutcome::Local;
                }
                match self.controller.add_filter(kind) {
                    Ok(()) => {
                        let index = self
                            .controller
                            .draft_filters()
                            .map_or(0, |filters| filters.filters.len().saturating_sub(1));
                        self.select_filter(index, cx);
                        self.message = Some(format!(
                            "{} added to the draft chain. Apply filters to use it.",
                            kind.label()
                        ));
                    }
                    Err(error) => self.message = Some(error.to_string()),
                }
                cx.notify();
                PanelOutcome::Local
            }
            PanelAction::SelectFilter(index) => {
                self.select_filter(index, cx);
                PanelOutcome::Local
            }
            PanelAction::CloseFilterEditor => {
                self.close_filter_editor(cx);
                PanelOutcome::Local
            }
            PanelAction::DisableFilter(index) => {
                self.disable_filter(index, cx);
                PanelOutcome::Local
            }
            PanelAction::EnableFilter(disabled_index) => {
                self.enable_filter(disabled_index, cx);
                PanelOutcome::Local
            }
            PanelAction::RemoveDisabledFilter(disabled_index) => {
                self.remove_disabled_filter(disabled_index, cx);
                PanelOutcome::Local
            }
            PanelAction::ToggleSpeedMenu => {
                self.toggle_overlay(PanelOverlay::SpeedMenu);
                cx.notify();
                PanelOutcome::Local
            }
            PanelAction::ToggleSecondaryTools => {
                self.secondary_tools.toggle();
                cx.notify();
                PanelOutcome::Local
            }
            PanelAction::ToggleFilterDrawer => {
                self.filter_drawer.toggle();
                cx.notify();
                PanelOutcome::Local
            }
            PanelAction::ToggleFilterChoices => {
                self.toggle_overlay(PanelOverlay::FilterChoices);
                cx.notify();
                PanelOutcome::Local
            }
            PanelAction::SelectTimeUnit(unit) => {
                self.time_unit = unit;
                if self.overlay == PanelOverlay::TimeUnitMenu {
                    self.overlay = PanelOverlay::None;
                }
                cx.notify();
                PanelOutcome::Local
            }
            PanelAction::ToggleTimeUnitMenu => {
                self.toggle_overlay(PanelOverlay::TimeUnitMenu);
                cx.notify();
                PanelOutcome::Local
            }
            PanelAction::SelectExportMode(mode) => {
                self.export_mode = mode;
                self.message = Some(format!("{} selected. No export requested.", mode.label()));
                cx.notify();
                PanelOutcome::Local
            }
            PanelAction::TogglePlayback => {
                PanelOutcome::Request(self.controller.request_toggle_playback())
            }
            PanelAction::SelectRate(rate) => {
                if self.overlay == PanelOverlay::SpeedMenu {
                    self.overlay = PanelOverlay::None;
                }
                PanelOutcome::Request(self.controller.request_rate(rate.value()))
            }
            PanelAction::StepBackward => {
                PanelOutcome::Request(self.controller.request_step_backward())
            }
            PanelAction::StepForward => {
                PanelOutcome::Request(self.controller.request_step_forward())
            }
            PanelAction::SetInPoint => {
                PanelOutcome::Request(self.controller.request_set_in_point())
            }
            PanelAction::SetOutPoint => {
                PanelOutcome::Request(self.controller.request_set_out_point())
            }
            PanelAction::ClearRange => match self.controller.request_set_playback_loop(false) {
                Err(error) => PanelOutcome::Request(Err(error)),
                Ok(_) => {
                    let range = self
                        .controller
                        .snapshot()
                        .map(|snapshot| snapshot.timeline.sensor_time_range.as_exclusive_range());
                    PanelOutcome::Request(
                        range.map_or(Err(ReplayControllerError::NoTimeline), |range| {
                            self.controller.request_set_range(range)
                        }),
                    )
                }
            },
            PanelAction::RemoveFilter(index) => {
                let result = self.controller.remove_filter(index);
                if result.is_ok() {
                    self.clear_filter_edit();
                    self.selected_filter = match self.selected_filter {
                        Some(selected) if selected == index => None,
                        Some(selected) if selected > index => Some(selected - 1),
                        other => other,
                    };
                }
                PanelOutcome::Draft(result)
            }
            PanelAction::MoveFilterUp(index) => {
                let result = self.controller.move_filter(index, true);
                if result.is_ok() {
                    self.clear_filter_edit();
                    if self.selected_filter == Some(index) {
                        self.selected_filter = Some(index.saturating_sub(1));
                    } else if self.selected_filter == Some(index.saturating_sub(1)) {
                        self.selected_filter = Some(index);
                    }
                }
                PanelOutcome::Draft(result)
            }
            PanelAction::MoveFilterDown(index) => {
                let result = self.controller.move_filter(index, false);
                if result.is_ok() {
                    self.clear_filter_edit();
                    if self.selected_filter == Some(index) {
                        self.selected_filter = Some(index + 1);
                    } else if self.selected_filter == Some(index + 1) {
                        self.selected_filter = Some(index);
                    }
                }
                PanelOutcome::Draft(result)
            }
            PanelAction::TogglePolarityOn(index) => {
                PanelOutcome::Draft(self.controller.toggle_polarity(index, true))
            }
            PanelAction::TogglePolarityOff(index) => {
                PanelOutcome::Draft(self.controller.toggle_polarity(index, false))
            }
            PanelAction::ApplyFilters => {
                PanelOutcome::Request(self.controller.request_apply_filters())
            }
            PanelAction::ResetFilters => {
                self.selected_filter = None;
                self.clear_filter_edit();
                PanelOutcome::Request(self.controller.request_reset_filters())
            }
            PanelAction::ToggleBypass => {
                let bypassed = self
                    .controller
                    .snapshot()
                    .map(|snapshot| snapshot.filters_bypassed);
                PanelOutcome::Request(
                    bypassed.map_or(Err(ReplayControllerError::NoTimeline), |bypassed| {
                        self.controller.request_set_bypass(!bypassed)
                    }),
                )
            }
            PanelAction::ExportClip => {
                PanelOutcome::Request(self.controller.request_export_clip(self.export_mode))
            }
            PanelAction::CancelExport => {
                PanelOutcome::Cancel(self.controller.request_cancel_export())
            }
        }
    }

    pub(super) fn begin_filter_edit(
        &mut self,
        field: ReplayFilterField,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.controller.can_edit_filters() || matches!(&self.edit_session, EditSession::Time(_))
        {
            return;
        }
        let Some(value) = self
            .controller
            .draft_filters()
            .and_then(|filters| field.value(filters))
        else {
            return;
        };
        self.edit_session = EditSession::Filter(FilterEditSession {
            field,
            buffer: value,
        });
        self.selected_filter = Some(field.index);
        self.filter_scroll.scroll_to_item(field.index);
        self.message = Some(format!(
            "Editing {}. Enter commits the draft; Escape cancels.",
            field.parameter.label()
        ));
        self.edit_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn begin_time_edit(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if matches!(&self.edit_session, EditSession::Time(_)) || !self.controller.can_interact() {
            return;
        }
        let Some(bounds) = self
            .controller
            .snapshot()
            .map(|snapshot| snapshot.timeline.sensor_time_range)
        else {
            return;
        };
        let cursor_us = self.controller.displayed_cursor_us().or_else(|| {
            self.controller
                .snapshot()
                .map(|snapshot| snapshot.timeline.cursor_us)
        });
        let Some(cursor_us) = cursor_us else {
            return;
        };
        let position_us = bounds.elapsed_us(cursor_us);
        let input = cx.new(|cx| {
            ContextTextInput::new("Replay timecode", format_editable_timecode(position_us), cx)
        });
        let subscription =
            cx.subscribe(
                &input,
                |this, _, event: &ContextTextInputEvent, cx| match event {
                    ContextTextInputEvent::Submit(text) => this.submit_time_edit(text, cx),
                    ContextTextInputEvent::Cancel => this.cancel_time_edit(cx),
                },
            );
        let focus = input.focus_handle(cx);
        self.edit_session = EditSession::Time(TimeEditSession {
            input,
            error: None,
            _subscription: subscription,
        });
        window.focus(&focus, cx);
        self.message = Some(
            "Editing replay position. Enter seeks; Escape cancels. Use 00:01.250 or 12.5.".into(),
        );
        cx.notify();
    }

    fn submit_time_edit(&mut self, text: &str, cx: &mut Context<'_, Self>) {
        let Some(bounds) = self
            .controller
            .snapshot()
            .map(|snapshot| snapshot.timeline.sensor_time_range)
        else {
            self.fail_time_edit("No replay timeline is ready.", cx);
            return;
        };
        let target_us = match parse_replay_timecode(text, bounds) {
            Ok(target_us) => target_us,
            Err(error) => {
                self.fail_time_edit(error.to_string().as_str(), cx);
                return;
            }
        };
        match self.controller.request_seek(target_us) {
            Ok(_) => {
                self.scroll_seek.clear();
                if matches!(&self.edit_session, EditSession::Time(_)) {
                    self.edit_session = EditSession::None;
                }
                self.message = self.controller.last_message().map(str::to_owned);
                self.dispatch_with_supervisor(cx);
                cx.notify();
            }
            Err(error) => self.fail_time_edit(error.to_string().as_str(), cx),
        }
    }

    fn fail_time_edit(&mut self, message: &str, cx: &mut Context<'_, Self>) {
        let Some(session) = (match &mut self.edit_session {
            EditSession::Time(session) => Some(session),
            EditSession::None | EditSession::Filter(_) => None,
        }) else {
            return;
        };
        session.error = Some(message.to_owned());
        let input = session.input.clone();
        input.update(cx, |input, cx| {
            input.set_error(Some(message.to_owned()), cx)
        });
        self.message = Some(message.to_owned());
        cx.notify();
    }

    fn cancel_time_edit(&mut self, cx: &mut Context<'_, Self>) {
        if matches!(&self.edit_session, EditSession::Time(_)) {
            self.edit_session = EditSession::None;
            self.message = Some("Timecode edit cancelled.".into());
            cx.notify();
        }
    }

    pub(super) fn filter_field_key(
        &mut self,
        field: ReplayFilterField,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.controller.can_edit_filters() {
            return;
        }
        if self.editing_filter() != Some(field) {
            if event.keystroke.key.as_str() == "enter" {
                self.begin_filter_edit(field, window, cx);
            }
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" => {
                let Some(value) = self.filter_edit_buffer().map(str::to_owned) else {
                    return;
                };
                match self.controller.update_filter_parameter(field, &value) {
                    Ok(()) => {
                        self.clear_filter_edit();
                        self.message =
                            Some("Filter draft updated. Use Apply Filters to request it.".into());
                    }
                    Err(error) => self.message = Some(error.to_string()),
                }
                cx.notify();
            }
            "escape" => {
                self.clear_filter_edit();
                self.message = Some("Filter parameter edit cancelled.".into());
                cx.notify();
            }
            "backspace" => {
                if let EditSession::Filter(session) = &mut self.edit_session {
                    session.buffer.pop();
                }
                cx.notify();
            }
            value
                if matches!(value.as_bytes(), [byte] if byte.is_ascii_digit())
                    && self
                        .filter_edit_session()
                        .is_some_and(|session| session.buffer.len() < 40) =>
            {
                if let EditSession::Filter(session) = &mut self.edit_session {
                    session.buffer.push_str(value);
                }
                cx.notify();
            }
            _ => {}
        }
    }

    fn advance_scroll_seek(&mut self, cx: &mut Context<'_, Self>) -> bool {
        if !self.controller.can_interact() {
            return false;
        }
        let Some(cursor_us) = self.controller.displayed_cursor_us() else {
            return false;
        };
        let Some(target_us) = self
            .scroll_seek
            .dispatch_ready(self.controller.pending_request().is_some(), cursor_us)
        else {
            return false;
        };
        match self.controller.request_seek(target_us) {
            Ok(_) => {
                self.scroll_seek.mark_dispatched(target_us);
                self.message = self.controller.last_message().map(str::to_owned);
                cx.notify();
                true
            }
            Err(ReplayControllerError::RequestPending) => {
                self.scroll_seek.requeue(target_us);
                false
            }
            Err(error) => {
                self.scroll_seek.clear();
                self.message = Some(error.to_string());
                cx.notify();
                false
            }
        }
    }

    pub(super) fn scrub_by_scroll(
        &mut self,
        event: &ScrollEvent,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        if !self.controller.can_interact() || self.controller.scrub_in_progress() {
            return false;
        }
        let Some(bounds) = self
            .controller
            .snapshot()
            .map(|snapshot| snapshot.timeline.sensor_time_range)
        else {
            return false;
        };
        let width = self.track_geometry.get().width;
        let Some(current_us) = self.controller.displayed_cursor_us() else {
            return false;
        };
        let base_us = self.scroll_seek.base_target_us(current_us);
        let delta = scrub_scroll_delta(event.delta);
        let Some(target_us) = scroll_scrub_target_us(delta, width, bounds, base_us) else {
            return true;
        };
        self.scroll_seek.retain(target_us);
        self.advance_scroll_seek(cx);
        self.dispatch_with_supervisor(cx);
        cx.notify();
        true
    }

    pub(super) fn timeline_bounds(&self) -> Option<SensorTimeBounds> {
        self.controller
            .snapshot()
            .map(|snapshot| snapshot.timeline.sensor_time_range)
    }

    fn committed_range(&self) -> Option<SensorTimeRange> {
        let snapshot = self.controller.snapshot()?;
        match snapshot.timeline.selection() {
            Ok(selection) => selection,
            Err(_) => None,
        }
    }

    fn range_position_at_x(&self, x: f32) -> Option<(u64, SensorTimeBounds, f32)> {
        let bounds = self.timeline_bounds()?;
        let fraction = match self.track_geometry.get().fraction(x) {
            Ok(fraction) => fraction,
            Err(_) => return None,
        };
        let sensor_time_us = match bounds.sensor_time_at_fraction(fraction) {
            Ok(sensor_time_us) => sensor_time_us,
            Err(_) => return None,
        };
        Some((sensor_time_us, bounds, fraction))
    }

    pub(super) fn begin_range_drag(
        &mut self,
        x: f32,
        mode: RangeDragMode,
        cx: &mut Context<'_, Self>,
    ) {
        let Some((sensor_time_us, _, _)) = self.range_position_at_x(x) else {
            return;
        };
        let original = self.committed_range();
        let Some(drag) = RangeDrag::new(mode, sensor_time_us, original) else {
            return;
        };
        self.range_drag = Some(drag);
        cx.notify();
    }

    pub(super) fn update_range_drag(&mut self, x: f32, cx: &mut Context<'_, Self>) {
        if self.range_drag.is_none() {
            return;
        }
        let Some((sensor_time_us, _, _)) = self.range_position_at_x(x) else {
            return;
        };
        if let Some(drag) = self.range_drag.as_mut() {
            drag.selection.update(sensor_time_us);
            cx.notify();
        }
    }

    pub(super) fn finish_range_drag(&mut self, cx: &mut Context<'_, Self>) {
        let Some(drag) = self.range_drag.take() else {
            return;
        };
        let Some(bounds) = self.timeline_bounds() else {
            return;
        };
        let Some((_, current_us)) = drag.selection.draft() else {
            return;
        };
        let range = drag.range(bounds);
        let result = match range {
            Some(range) => self.controller.request_select_range(range).map(|_| ()),
            None => self.controller.request_seek(current_us).map(|_| ()),
        };
        match result {
            Ok(()) => {
                if range.is_some()
                    && let Err(error) = self.controller.request_set_playback_loop(true)
                {
                    self.message = Some(error.to_string());
                }
                self.dispatch_with_supervisor(cx);
            }
            Err(error) => self.message = Some(error.to_string()),
        }
        cx.notify();
    }

    pub(super) fn scrub_at_x(
        &mut self,
        x: f32,
        cx: &mut Context<'_, Self>,
    ) -> Result<(), ReplayControllerError> {
        let range = self
            .controller
            .snapshot()
            .ok_or(ReplayControllerError::NoTimeline)?
            .timeline
            .sensor_time_range;
        let fraction = self.track_geometry.get().fraction(x)?;
        let sensor_time = range.sensor_time_at_fraction(fraction)?;
        let result = self.controller.update_scrub(sensor_time);
        if result.is_ok() {
            self.dispatch_with_supervisor(cx);
        }
        result
    }

    pub(super) fn timeline_key(&mut self, event: &KeyDownEvent, cx: &mut Context<'_, Self>) {
        if event.is_held {
            return;
        }
        if event.keystroke.key == "escape" && self.controller.scrub_in_progress() {
            match self.controller.cancel_scrub() {
                Ok(_) => {
                    self.scroll_seek.clear();
                    self.message = self.controller.last_message().map(str::to_owned);
                }
                Err(error) => self.message = Some(error.to_string()),
            }
            self.dispatch_with_supervisor(cx);
            cx.notify();
            return;
        }
        if let Some(action) = self.playback_shortcuts.action_for(&event.keystroke) {
            self.activate_playback_shortcut(action, cx);
        }
    }

    pub(crate) fn activate_playback_shortcut(
        &mut self,
        action: PlaybackAction,
        cx: &mut Context<'_, Self>,
    ) {
        let timeline = self
            .controller
            .snapshot()
            .map(|snapshot| (snapshot.timeline.sensor_time_range, snapshot.timeline.rate));
        let result = match action {
            PlaybackAction::TogglePlayback => self.controller.request_toggle_playback().map(|_| ()),
            PlaybackAction::SeekBackward => self
                .controller
                .request_relative_seek(-SEEK_STEP_US)
                .map(|_| ()),
            PlaybackAction::SeekForward => self
                .controller
                .request_relative_seek(SEEK_STEP_US)
                .map(|_| ()),
            PlaybackAction::SeekBackwardLong => self
                .controller
                .request_relative_seek(-SEEK_LONG_US)
                .map(|_| ()),
            PlaybackAction::SeekForwardLong => self
                .controller
                .request_relative_seek(SEEK_LONG_US)
                .map(|_| ()),
            PlaybackAction::StepBackward => self.controller.request_step_backward().map(|_| ()),
            PlaybackAction::StepForward => self.controller.request_step_forward().map(|_| ()),
            PlaybackAction::JumpStart => match timeline {
                Some((bounds, _)) => self.controller.request_seek(bounds.start_us).map(|_| ()),
                None => Err(ReplayControllerError::NoTimeline),
            },
            PlaybackAction::JumpEnd => match timeline {
                Some((bounds, _)) => self
                    .controller
                    .request_seek(bounds.last_sensor_time_us())
                    .map(|_| ()),
                None => Err(ReplayControllerError::NoTimeline),
            },
            PlaybackAction::ToggleLoop => match self.controller.effective_playback_loop() {
                Some(enabled) => self
                    .controller
                    .request_set_playback_loop(!enabled)
                    .map(|_| ()),
                None => Err(ReplayControllerError::NoTimeline),
            },
            PlaybackAction::SetInPoint => self.controller.request_set_in_point().map(|_| ()),
            PlaybackAction::SetOutPoint => self.controller.request_set_out_point().map(|_| ()),
            PlaybackAction::ClearRange => match timeline {
                Some((bounds, _)) => self
                    .controller
                    .request_set_range(bounds.as_exclusive_range())
                    .map(|_| ()),
                None => Err(ReplayControllerError::NoTimeline),
            },
            PlaybackAction::SpeedDown | PlaybackAction::SpeedUp => match timeline {
                Some((_, rate)) => {
                    let up = action == PlaybackAction::SpeedUp;
                    ReplayRate::step(rate, up).map_or_else(
                        || {
                            Err(ReplayControllerError::InvalidParameters(if up {
                                ReplayParameterError::FastestPlaybackSpeed
                            } else {
                                ReplayParameterError::SlowestPlaybackSpeed
                            }))
                        },
                        |rate| self.controller.request_rate(rate.value()).map(|_| ()),
                    )
                }
                None => Err(ReplayControllerError::NoTimeline),
            },
        };
        match result {
            Ok(_) => {
                self.scroll_seek.clear();
                self.message = self.controller.last_message().map(str::to_owned);
            }
            Err(error) => self.message = Some(error.to_string()),
        }
        self.dispatch_with_supervisor(cx);
        cx.notify();
    }

    pub(super) fn gate_text(&self) -> String {
        match self.controller.gate() {
            ReplayTransportGate::ReplayOnly => "Replay controls need a replay recording.".into(),
            ReplayTransportGate::LiveSession => "Replay is unavailable during live capture.".into(),
            ReplayTransportGate::LiveRecording => "Replay is unavailable while recording.".into(),
            ReplayTransportGate::Inactive if self.controller.host.replay_completed => {
                "Replay finished. Replay from Start to watch it again.".into()
            }
            ReplayTransportGate::Inactive => "Open a recording.".into(),
            ReplayTransportGate::Connecting => "Preparing replay\u{2026}".into(),
            ReplayTransportGate::Failed => {
                "Replay could not open. Choose the recording again.".into()
            }
            ReplayTransportGate::Connected => self
                .controller
                .pending_dispatch_state()
                .map(|state| format!("{state}."))
                .or_else(|| {
                    self.controller
                        .request
                        .terminal()
                        .map(|(_, message)| format!("Replay: {message}"))
                })
                .or_else(|| self.message.clone())
                .or_else(|| self.controller.last_message().map(str::to_owned))
                .unwrap_or_else(|| "Replay is ready.".into()),
        }
    }

    pub(super) fn finish_scrub(
        &mut self,
        x: f32,
        _window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.controller.scrub_in_progress() {
            return;
        }
        if self.controller.can_interact()
            && let Err(error) = self.scrub_at_x(x, cx)
        {
            self.message = Some(error.to_string());
        }
        match self.controller.release_scrub() {
            Ok(Some(_)) => self.message = self.controller.last_message().map(str::to_owned),
            Ok(None) => {}
            Err(error) => self.message = Some(error.to_string()),
        }
        self.dispatch_with_supervisor(cx);
        cx.notify();
    }

    pub(super) fn prepare_render(
        &mut self,
        now: Instant,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.controller.ensure_playback_cursor_clock_at(now);
        let animating = self.controller.cursor_animation_active_at(now);
        self.schedule_cursor_animation(animating, window, cx);
    }
}

pub(super) fn scrub_scroll_delta(delta: ScrollDelta) -> ScrubScrollDelta {
    match delta {
        ScrollDelta::Pixels(delta) => ScrubScrollDelta::Pixels {
            x: f32::from(delta.x),
            y: f32::from(delta.y),
        },
        ScrollDelta::Lines(delta) => ScrubScrollDelta::Lines {
            x: delta.x,
            y: delta.y,
        },
    }
}
