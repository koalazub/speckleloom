use std::time::Instant;

use rune::{KeyEvent, Phase, TextEdit};

use crate::capture_protocol::Source;
use crate::playback_shortcuts::{PlaybackAction, PlaybackShortcuts};
use crate::replay_analysis::{
    ClipExportMode, ClipExportProgress, DEFAULT_PLAYBACK_RATE, FilterParameter, MAX_FILTER_COUNT,
    ReplayAnalysisController, ReplayAnalysisProgressEvent, ReplayAnalysisRequest,
    ReplayAnalysisResult, ReplayAnalysisSnapshot, ReplayControllerError, ReplayExportCancelRequest,
    ReplayFilterChain, ReplayFilterField, ReplayFilterKind, ReplayFilterSpec, ReplayHostContext,
    ReplayOperation, ReplayParameterError, ReplayRate, ReplayRequestId, ReplaySessionGeneration,
    ReplayTransportGate, SensorTimeBounds, SensorTimeRange,
};

pub mod shortcuts;
pub mod timecode;
mod view;

pub use shortcuts::{action_for_key_event, load_shortcut_pairs, shortcut_key_from_event};
pub use timecode::{
    ReplayTimeUnit, TimecodeParseError, format_bounds, format_duration_us,
    format_editable_timecode, format_range, format_relative_time, parse_replay_timecode,
};
pub use view::view;

pub const SEEK_STEP_US: i64 = 5_000_000;
pub const SEEK_LONG_US: i64 = 10_000_000;
pub const COMPACT_VIEWPORT_HEIGHT: f32 = 820.0;
pub const MAX_ACTIVITY_BINS: usize = 256;

#[derive(Debug, thiserror::Error)]
pub enum ReplayUiError {
    #[error("{source}")]
    Controller {
        #[source]
        source: ReplayControllerError,
    },
    #[error("{source}")]
    Shortcut {
        #[source]
        source: app_service_core::ShortcutError,
    },
    #[error("{source}")]
    Timecode {
        #[source]
        source: TimecodeParseError,
    },
}

impl ReplayUiError {
    pub fn user_message(&self) -> String {
        self.to_string()
    }
}

impl From<ReplayControllerError> for ReplayUiError {
    fn from(source: ReplayControllerError) -> Self {
        Self::Controller { source }
    }
}

impl From<TimecodeParseError> for ReplayUiError {
    fn from(source: TimecodeParseError) -> Self {
        Self::Timecode { source }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelOverlay {
    None,
    TimeUnitMenu,
    SpeedMenu,
    FilterChoices,
    RerunDetails,
}

impl Default for PanelOverlay {
    fn default() -> Self {
        Self::None
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Disclosure {
    #[default]
    Collapsed,
    Expanded,
}

impl Disclosure {
    pub fn is_open(self) -> bool {
        matches!(self, Self::Expanded)
    }

    pub fn toggle(&mut self) {
        *self = match self {
            Self::Collapsed => Self::Expanded,
            Self::Expanded => Self::Collapsed,
        };
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FilterDrawerState {
    #[default]
    Closed,
    Open,
}

impl FilterDrawerState {
    pub fn is_open(self) -> bool {
        matches!(self, Self::Open)
    }

    pub fn toggle(&mut self) {
        *self = match self {
            Self::Closed => Self::Open,
            Self::Open => Self::Closed,
        };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangeDragMode {
    New,
    MoveIn,
    MoveOut,
    Move,
}

#[derive(Clone, Copy, Debug)]
enum RangeDragGesture {
    Select {
        anchor_us: u64,
    },
    ResizeIn {
        original: SensorTimeRange,
    },
    ResizeOut {
        original: SensorTimeRange,
    },
    Move {
        original: SensorTimeRange,
        anchor_us: u64,
    },
}

#[derive(Clone, Copy, Debug)]
pub struct RangeDragState {
    gesture: RangeDragGesture,
    current_us: u64,
}

impl RangeDragState {
    pub fn new(mode: RangeDragMode, at_us: u64, original: Option<SensorTimeRange>) -> Option<Self> {
        let gesture = match (mode, original) {
            (RangeDragMode::New, _) => RangeDragGesture::Select { anchor_us: at_us },
            (RangeDragMode::MoveIn, Some(original)) => RangeDragGesture::ResizeIn { original },
            (RangeDragMode::MoveOut, Some(original)) => RangeDragGesture::ResizeOut { original },
            (RangeDragMode::Move, Some(original)) => RangeDragGesture::Move {
                original,
                anchor_us: at_us,
            },
            (RangeDragMode::MoveIn | RangeDragMode::MoveOut | RangeDragMode::Move, None) => {
                return None;
            }
        };
        Some(Self {
            gesture,
            current_us: at_us,
        })
    }

    pub fn update(&mut self, sensor_time_us: u64) {
        self.current_us = sensor_time_us;
    }

    pub fn current_us(&self) -> u64 {
        self.current_us
    }

    pub fn range(&self, bounds: SensorTimeBounds) -> Option<SensorTimeRange> {
        let last = u128::from(bounds.end_us_inclusive);
        let current = u128::from(self.current_us).min(last);
        let (start, end_inclusive) = match self.gesture {
            RangeDragGesture::Select { anchor_us } => {
                let anchor = u128::from(anchor_us).min(last);
                let (low, high) = if anchor <= current {
                    (anchor, current)
                } else {
                    (current, anchor)
                };
                if low == high {
                    return None;
                }
                (low, high)
            }
            RangeDragGesture::ResizeIn { original } => {
                let end_exclusive = original.end_us_exclusive;
                let end_inclusive = end_exclusive.checked_sub(1)?;
                if end_inclusive > last {
                    return None;
                }
                (current.min(end_inclusive), end_inclusive)
            }
            RangeDragGesture::ResizeOut { original } => {
                let start_us = u128::from(original.start_us);
                (start_us, current.max(start_us).min(last))
            }
            RangeDragGesture::Move {
                original,
                anchor_us,
            } => {
                let start_original = u128::from(original.start_us);
                let span = original.end_us_exclusive.checked_sub(start_original)?;
                let delta = i128::from(self.current_us) - i128::from(anchor_us);
                let minimum_start = i128::from(bounds.start_us);
                let maximum_start = last
                    .checked_add(1)
                    .and_then(|total| total.checked_sub(span))
                    .map(|value| value as i128)
                    .unwrap_or(minimum_start);
                let start = (i128::from(original.start_us) + delta)
                    .clamp(minimum_start, maximum_start.max(minimum_start))
                    as u128;
                let end_inclusive = start.checked_add(span)?.checked_sub(1)?;
                (start, end_inclusive)
            }
        };
        if end_inclusive < start {
            return None;
        }
        let end_exclusive = end_inclusive.checked_add(1)?.min(last.checked_add(1)?);
        let Ok(start_u64) = u64::try_from(start) else {
            return None;
        };
        match SensorTimeRange::new(start_u64, end_exclusive) {
            Ok(range) => Some(range),
            Err(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScrollSeekCoalescer {
    pub in_flight_target_us: Option<u64>,
    pub latest_target_us: Option<u64>,
}

impl ScrollSeekCoalescer {
    pub fn base_target_us(&self, cursor_us: u64) -> u64 {
        self.latest_target_us
            .or(self.in_flight_target_us)
            .unwrap_or(cursor_us)
    }

    pub fn retain(&mut self, target_us: u64) {
        self.latest_target_us = Some(target_us);
    }

    pub fn dispatch_ready(&mut self, request_in_flight: bool, cursor_us: u64) -> Option<u64> {
        if request_in_flight || self.in_flight_target_us.is_some() {
            return None;
        }
        let target_us = self.latest_target_us.take()?;
        (target_us != cursor_us).then_some(target_us)
    }

    pub fn mark_dispatched(&mut self, target_us: u64) {
        self.in_flight_target_us = Some(target_us);
    }

    pub fn requeue(&mut self, target_us: u64) {
        self.latest_target_us = Some(target_us);
    }

    pub fn settle(&mut self) {
        self.in_flight_target_us = None;
    }

    pub fn clear(&mut self) {
        self.in_flight_target_us = None;
        self.latest_target_us = None;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisabledFilter {
    pub spec: ReplayFilterSpec,
    pub position: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterEditSession {
    pub field: ReplayFilterField,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TimeEditSession {
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TrackGeometry {
    pub left: f32,
    pub width: f32,
}

impl TrackGeometry {
    pub fn fraction(self, x: f32) -> Result<f32, ReplayControllerError> {
        if !self.left.is_finite() || !self.width.is_finite() || self.width <= 0.0 || !x.is_finite()
        {
            return Err(ReplayControllerError::InvalidParameters(
                ReplayParameterError::TimelineLayoutUnavailable,
            ));
        }
        Ok(((x - self.left) / self.width).clamp(0.0, 1.0))
    }

    pub fn x_for_fraction(self, fraction: f32) -> f32 {
        self.left + self.width * fraction.clamp(0.0, 1.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayPanelAction {
    SelectTimeUnit(ReplayTimeUnit),
    ToggleTimeUnitMenu,
    SelectRate(ReplayRate),
    ToggleSpeedMenu,
    TogglePlayback,
    SeekBackward,
    SeekForward,
    StepBackward,
    StepForward,
    JumpStart,
    JumpEnd,
    SetInPoint,
    SetOutPoint,
    ClearRange,
    ToggleLoop,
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
    ToggleRerunDetails,
}

enum ActionOutcome {
    Local,
    Request(Result<(), ReplayControllerError>),
    Draft(Result<(), ReplayControllerError>),
    Cancel(Result<(), ReplayControllerError>),
}

pub fn filter_kind_label(kind: ReplayFilterKind) -> &'static str {
    match kind {
        ReplayFilterKind::TemporalRange => "Temporal range",
        ReplayFilterKind::SpatialRoi => "Spatial ROI",
        ReplayFilterKind::Polarity => "Polarity",
        ReplayFilterKind::PerPixelRefractory => "Per-pixel refractory",
        ReplayFilterKind::SpatiotemporalNeighbor => "Spatiotemporal neighbor",
    }
}

pub fn filter_add_element_id(kind: ReplayFilterKind) -> &'static str {
    match kind {
        ReplayFilterKind::TemporalRange => "replay-filter-add-temporal-range",
        ReplayFilterKind::SpatialRoi => "replay-filter-add-roi",
        ReplayFilterKind::Polarity => "replay-filter-add-polarity",
        ReplayFilterKind::PerPixelRefractory => "replay-filter-add-refractory",
        ReplayFilterKind::SpatiotemporalNeighbor => "replay-filter-add-neighbor",
    }
}

pub fn filter_parameter_key(parameter: FilterParameter) -> &'static str {
    match parameter {
        FilterParameter::TemporalStart => "start-us",
        FilterParameter::TemporalEnd => "end-us-exclusive",
        FilterParameter::RoiXMin => "x-min",
        FilterParameter::RoiYMin => "y-min",
        FilterParameter::RoiXMaxExclusive => "x-max-exclusive",
        FilterParameter::RoiYMaxExclusive => "y-max-exclusive",
        FilterParameter::RefractoryUs => "refractory-us",
        FilterParameter::NeighborWindowUs => "time-window-us",
        FilterParameter::NeighborRadiusPx => "radius-px",
        FilterParameter::NeighborMinimum => "min-neighbors",
    }
}

pub fn filter_parameter_label(parameter: FilterParameter) -> &'static str {
    match parameter {
        FilterParameter::TemporalStart => "Start · sensor µs",
        FilterParameter::TemporalEnd => "End exclusive · sensor µs",
        FilterParameter::RoiXMin => "X minimum · px",
        FilterParameter::RoiYMin => "Y minimum · px",
        FilterParameter::RoiXMaxExclusive => "X maximum exclusive · px",
        FilterParameter::RoiYMaxExclusive => "Y maximum exclusive · px",
        FilterParameter::RefractoryUs => "Per-pixel refractory · µs",
        FilterParameter::NeighborWindowUs => "Neighbor time window · µs",
        FilterParameter::NeighborRadiusPx => "Neighbor radius · px (1–4)",
        FilterParameter::NeighborMinimum => "Minimum neighbors · count",
    }
}

pub fn filter_parameters_for_kind(kind: ReplayFilterKind) -> &'static [FilterParameter] {
    match kind {
        ReplayFilterKind::TemporalRange => {
            &[FilterParameter::TemporalStart, FilterParameter::TemporalEnd]
        }
        ReplayFilterKind::SpatialRoi => &[
            FilterParameter::RoiXMin,
            FilterParameter::RoiYMin,
            FilterParameter::RoiXMaxExclusive,
            FilterParameter::RoiYMaxExclusive,
        ],
        ReplayFilterKind::Polarity => &[],
        ReplayFilterKind::PerPixelRefractory => &[FilterParameter::RefractoryUs],
        ReplayFilterKind::SpatiotemporalNeighbor => &[
            FilterParameter::NeighborWindowUs,
            FilterParameter::NeighborRadiusPx,
            FilterParameter::NeighborMinimum,
        ],
    }
}

pub fn filter_field_value(filters: &ReplayFilterChain, field: ReplayFilterField) -> Option<String> {
    let filter = filters.filters.get(field.index)?;
    Some(match (filter, field.parameter) {
        (ReplayFilterSpec::TemporalRange(filter), FilterParameter::TemporalStart) => {
            filter.start_us.to_string()
        }
        (ReplayFilterSpec::TemporalRange(filter), FilterParameter::TemporalEnd) => {
            filter.end_us_exclusive.to_string()
        }
        (ReplayFilterSpec::SpatialRoi(filter), FilterParameter::RoiXMin) => {
            filter.x_min.to_string()
        }
        (ReplayFilterSpec::SpatialRoi(filter), FilterParameter::RoiYMin) => {
            filter.y_min.to_string()
        }
        (ReplayFilterSpec::SpatialRoi(filter), FilterParameter::RoiXMaxExclusive) => {
            filter.x_max_exclusive.to_string()
        }
        (ReplayFilterSpec::SpatialRoi(filter), FilterParameter::RoiYMaxExclusive) => {
            filter.y_max_exclusive.to_string()
        }
        (ReplayFilterSpec::PerPixelRefractory(filter), FilterParameter::RefractoryUs) => {
            filter.refractory_us.to_string()
        }
        (ReplayFilterSpec::SpatiotemporalNeighbor(filter), FilterParameter::NeighborWindowUs) => {
            filter.time_window_us.to_string()
        }
        (ReplayFilterSpec::SpatiotemporalNeighbor(filter), FilterParameter::NeighborRadiusPx) => {
            filter.radius_px.to_string()
        }
        (ReplayFilterSpec::SpatiotemporalNeighbor(filter), FilterParameter::NeighborMinimum) => {
            filter.min_neighbors.to_string()
        }
        _ => return None,
    })
}

pub fn filter_spec_summary(spec: &ReplayFilterSpec) -> String {
    match spec {
        ReplayFilterSpec::TemporalRange(filter) => format!(
            "[{}, {})",
            format_duration_us(u128::from(filter.start_us)),
            format_duration_us(filter.end_us_exclusive)
        ),
        ReplayFilterSpec::SpatialRoi(filter) => format!(
            "X [{}, {}) · Y [{}, {}) px",
            filter.x_min, filter.x_max_exclusive, filter.y_min, filter.y_max_exclusive
        ),
        ReplayFilterSpec::Polarity(filter) => match (filter.include_on, filter.include_off) {
            (true, true) => "ON and OFF".into(),
            (true, false) => "ON only".into(),
            (false, true) => "OFF only".into(),
            (false, false) => "No polarity".into(),
        },
        ReplayFilterSpec::PerPixelRefractory(filter) => {
            format_duration_us(u128::from(filter.refractory_us))
        }
        ReplayFilterSpec::SpatiotemporalNeighbor(filter) => format!(
            "{} · radius {} px · at least {} neighbors",
            format_duration_us(u128::from(filter.time_window_us)),
            filter.radius_px,
            filter.min_neighbors
        ),
    }
}

pub fn rate_element_id(rate: ReplayRate) -> &'static str {
    match rate {
        ReplayRate::Tenth => "replay-speed-0-1",
        ReplayRate::Quarter => "replay-speed-0-25",
        ReplayRate::Half => "replay-speed-0-5",
        ReplayRate::Normal => "replay-speed-1",
        ReplayRate::Double => "replay-speed-2",
    }
}

pub struct ReplayState {
    pub ready: bool,
    pub controller: ReplayAnalysisController,
    pub overlay: PanelOverlay,
    pub secondary_tools: Disclosure,
    pub filter_drawer: FilterDrawerState,
    pub time_unit: ReplayTimeUnit,
    pub export_mode: ClipExportMode,
    pub selected_filter: Option<usize>,
    pub disabled_filters: Vec<DisabledFilter>,
    pub filter_edit: Option<FilterEditSession>,
    pub filter_edit_text: TextEdit,
    pub timecode_edit: TextEdit,
    pub time_edit: Option<TimeEditSession>,
    pub scroll_seek: ScrollSeekCoalescer,
    pub playback_shortcuts: PlaybackShortcuts,
    pub range_drag: Option<RangeDragState>,
    pub track_geometry: TrackGeometry,
    pub message: Option<String>,
    pub developer_mode: bool,
    connected_generation: Option<ReplaySessionGeneration>,
    outbox_requests: Vec<ReplayAnalysisRequest>,
    outbox_export_cancels: Vec<ReplayExportCancelRequest>,
}

impl Default for ReplayState {
    fn default() -> Self {
        Self {
            ready: false,
            controller: ReplayAnalysisController::default(),
            overlay: PanelOverlay::None,
            secondary_tools: Disclosure::Collapsed,
            filter_drawer: FilterDrawerState::Closed,
            time_unit: ReplayTimeUnit::Clock,
            export_mode: ClipExportMode::OriginalEvents,
            selected_filter: None,
            disabled_filters: Vec::new(),
            filter_edit: None,
            filter_edit_text: TextEdit::default(),
            timecode_edit: TextEdit::default(),
            time_edit: None,
            scroll_seek: ScrollSeekCoalescer::default(),
            playback_shortcuts: PlaybackShortcuts::default(),
            range_drag: None,
            track_geometry: TrackGeometry::default(),
            message: None,
            developer_mode: false,
            connected_generation: None,
            outbox_requests: Vec::new(),
            outbox_export_cancels: Vec::new(),
        }
    }
}

impl ReplayState {
    pub fn snapshot(&self) -> Option<&ReplayAnalysisSnapshot> {
        self.controller.snapshot()
    }

    pub fn draft_filters(&self) -> Option<&ReplayFilterChain> {
        self.controller.draft_filters()
    }

    pub fn gate(&self) -> ReplayTransportGate {
        self.controller.gate()
    }

    pub fn can_interact(&self) -> bool {
        self.controller.can_interact()
    }

    pub fn can_request(&self) -> bool {
        self.controller.can_interact() && self.controller.pending_request().is_none()
    }

    pub fn can_edit_filters(&self) -> bool {
        self.controller.can_edit_filters()
    }

    pub fn filters_dirty(&self) -> bool {
        self.controller.filters_dirty()
    }

    pub fn pending_request(&self) -> Option<&ReplayAnalysisRequest> {
        self.controller.pending_request()
    }

    pub fn export_progress(&self) -> Option<&ClipExportProgress> {
        self.controller.export_progress()
    }

    pub fn export_cancel_requested(&self) -> bool {
        self.controller.export_cancel_requested()
    }

    pub fn can_cancel_export(&self) -> bool {
        self.controller.can_cancel_export()
    }

    pub fn pending_dispatch_state(&self) -> Option<&'static str> {
        self.controller.pending_dispatch_state()
    }

    pub fn connected_generation(&self) -> Option<ReplaySessionGeneration> {
        self.connected_generation
    }

    pub fn displayed_cursor_us(&self) -> Option<u64> {
        self.controller.displayed_cursor_us()
    }

    pub fn scrub_in_progress(&self) -> bool {
        self.controller.scrub_in_progress()
    }

    pub fn scrub_target_us(&self) -> Option<u64> {
        self.controller.scrub_target_us()
    }

    pub fn last_scrub_paint_latency(&self) -> Option<std::time::Duration> {
        self.controller.last_scrub_paint_latency()
    }

    pub fn last_message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    pub fn host_context(&self) -> ReplayHostContext {
        self.controller.host_context()
    }

    pub fn set_host_context(&mut self, host: ReplayHostContext) {
        if self.controller.host_context() == host {
            return;
        }
        self.controller.set_host_context(host);
        self.overlay = PanelOverlay::None;
        self.secondary_tools = Disclosure::Collapsed;
        self.filter_drawer = FilterDrawerState::Closed;
        self.selected_filter = None;
        self.disabled_filters.clear();
        self.clear_filter_edit();
        self.time_edit = None;
        self.timecode_edit.replace_text("");
        self.scroll_seek.clear();
        self.range_drag = None;
        self.track_geometry = TrackGeometry::default();
        self.message = None;
        self.connected_generation = None;
        self.outbox_requests.clear();
        self.outbox_export_cancels.clear();
    }

    pub fn sync_host_context(&mut self, host: ReplayHostContext, developer_mode: bool) {
        self.set_host_context(host);
        self.set_developer_mode(developer_mode);
    }

    pub fn set_developer_mode(&mut self, enabled: bool) {
        self.developer_mode = enabled;
    }

    pub fn set_playback_shortcuts(&mut self, shortcuts: PlaybackShortcuts) {
        self.playback_shortcuts = shortcuts;
    }

    pub fn playback_shortcuts(&self) -> &PlaybackShortcuts {
        &self.playback_shortcuts
    }

    pub fn load_playback_shortcuts(
        &mut self,
        pairs: &[(String, String)],
    ) -> Result<(), ReplayUiError> {
        let loaded = load_shortcut_pairs(pairs)?;
        self.playback_shortcuts = loaded;
        Ok(())
    }

    pub fn set_track_geometry(&mut self, left: f32, width: f32) {
        if left.is_finite() && width.is_finite() && width > 0.0 {
            self.track_geometry = TrackGeometry { left, width };
        }
    }

    pub fn intake_timeline_for_source(
        &mut self,
        source_generation: u64,
        generation: ReplaySessionGeneration,
        snapshot: ReplayAnalysisSnapshot,
    ) -> Result<bool, ReplayUiError> {
        let previous_generation = self.connected_generation;
        let result = self
            .controller
            .accept_timeline_for_source(source_generation, generation, snapshot)
            .map_err(ReplayUiError::from)?;
        if result {
            self.connected_generation = Some(generation);
            self.scroll_seek.clear();
            self.time_edit = None;
            self.timecode_edit.replace_text("");
            self.message = self.controller.last_message().map(str::to_owned);
            if previous_generation != Some(generation) {
                self.outbox_requests.clear();
                self.outbox_export_cancels.clear();
            }
        }
        Ok(result)
    }

    pub fn intake_timeline_snapshot(
        &mut self,
        generation: ReplaySessionGeneration,
        snapshot: ReplayAnalysisSnapshot,
    ) -> Result<bool, ReplayUiError> {
        let Some(source_generation) = self.controller.host_context().source_generation else {
            return Ok(false);
        };
        self.intake_timeline_for_source(source_generation, generation, snapshot)
    }

    pub fn accept_timeline(
        &mut self,
        generation: ReplaySessionGeneration,
        snapshot: ReplayAnalysisSnapshot,
    ) -> Result<bool, ReplayUiError> {
        self.intake_timeline_snapshot(generation, snapshot)
    }

    pub fn accept_timeline_for_source(
        &mut self,
        source_generation: u64,
        generation: ReplaySessionGeneration,
        snapshot: ReplayAnalysisSnapshot,
    ) -> Result<bool, ReplayUiError> {
        self.intake_timeline_for_source(source_generation, generation, snapshot)
    }

    pub fn intake_timeline(
        &mut self,
        generation: ReplaySessionGeneration,
        snapshot: ReplayAnalysisSnapshot,
    ) -> Result<bool, ReplayUiError> {
        self.intake_timeline_snapshot(generation, snapshot)
    }

    pub fn intake_progress(&mut self, event: ReplayAnalysisProgressEvent) -> bool {
        let accepted = self.controller.receive_progress(event);
        if accepted {
            self.message = self.controller.last_message().map(str::to_owned);
            self.drain_outbox();
        }
        accepted
    }

    pub fn intake_result(
        &mut self,
        result: ReplayAnalysisResult,
        preview_sequence: Option<u64>,
    ) -> bool {
        let accepted = self
            .controller
            .receive_result_with_preview(result, preview_sequence);
        if accepted {
            self.scroll_seek.settle();
            self.message = self.controller.last_message().map(str::to_owned);
            self.advance_scroll_seek();
            self.drain_outbox();
        }
        accepted
    }

    pub fn receive_result(&mut self, result: ReplayAnalysisResult) -> bool {
        self.intake_result(result, None)
    }

    pub fn receive_result_with_preview(
        &mut self,
        result: ReplayAnalysisResult,
        preview_sequence: Option<u64>,
    ) -> bool {
        self.intake_result(result, preview_sequence)
    }

    pub fn cancel_export_delivery_failed(
        &mut self,
        generation: ReplaySessionGeneration,
        export_request_id: ReplayRequestId,
        message: String,
    ) -> bool {
        let accepted =
            self.controller
                .cancel_delivery_failed(generation, export_request_id, message);
        if accepted {
            self.message = self.controller.last_message().map(str::to_owned);
        }
        accepted
    }

    pub fn cancel_delivery_failed(
        &mut self,
        generation: ReplaySessionGeneration,
        export_request_id: ReplayRequestId,
        message: String,
    ) -> bool {
        self.cancel_export_delivery_failed(generation, export_request_id, message)
    }

    pub fn intake_export_cancel_failed(
        &mut self,
        generation: ReplaySessionGeneration,
        export_request_id: ReplayRequestId,
        message: String,
    ) -> bool {
        self.cancel_export_delivery_failed(generation, export_request_id, message)
    }

    pub fn mark_dispatched(
        &mut self,
        generation: ReplaySessionGeneration,
        request_id: ReplayRequestId,
    ) -> bool {
        let accepted = self.controller.mark_dispatched(generation, request_id);
        if accepted {
            self.message = self.controller.last_message().map(str::to_owned);
        }
        accepted
    }

    pub fn reject_queued_request(
        &mut self,
        generation: ReplaySessionGeneration,
        request_id: ReplayRequestId,
        message: String,
    ) -> bool {
        let accepted = self
            .controller
            .reject_queued_request(generation, request_id, message);
        if accepted {
            self.scroll_seek.settle();
            self.message = self.controller.last_message().map(str::to_owned);
            self.advance_scroll_seek();
            self.drain_outbox();
        }
        accepted
    }

    pub fn request_deadline(&self) -> Option<Instant> {
        self.controller.request_deadline()
    }

    pub fn expire_request_at(&mut self, now: Instant) -> bool {
        let expired = self.controller.expire_request_at(now);
        if expired {
            self.scroll_seek.settle();
            self.message = self.controller.last_message().map(str::to_owned);
            self.advance_scroll_seek();
            self.drain_outbox();
        }
        expired
    }

    pub fn preview_frame_painted(&mut self, sequence: u64, sensor_time_us: u64) -> bool {
        let acknowledged = self
            .controller
            .preview_frame_painted(sequence, sensor_time_us);
        if acknowledged {
            self.message = self.controller.last_message().map(str::to_owned);
            self.advance_scroll_seek();
            self.drain_outbox();
        }
        acknowledged
    }

    pub fn take_outbound_requests(&mut self) -> Vec<ReplayAnalysisRequest> {
        self.drain_outbox();
        std::mem::take(&mut self.outbox_requests)
    }

    pub fn take_requests(&mut self) -> Vec<ReplayAnalysisRequest> {
        self.take_outbound_requests()
    }

    pub fn take_outbound_export_cancels(&mut self) -> Vec<ReplayExportCancelRequest> {
        self.drain_outbox();
        std::mem::take(&mut self.outbox_export_cancels)
    }

    pub fn take_export_cancel_requests(&mut self) -> Vec<ReplayExportCancelRequest> {
        self.take_outbound_export_cancels()
    }

    pub fn outbox_requests(&self) -> &[ReplayAnalysisRequest] {
        &self.outbox_requests
    }

    pub fn outbox_export_cancels(&self) -> &[ReplayExportCancelRequest] {
        &self.outbox_export_cancels
    }

    fn drain_outbox(&mut self) {
        let requests = self.controller.take_requests();
        let cancellations = self.controller.take_export_cancel_requests();
        self.outbox_requests.extend(requests);
        self.outbox_export_cancels.extend(cancellations);
    }

    fn advance_scroll_seek(&mut self) -> bool {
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
                true
            }
            Err(ReplayControllerError::RequestPending) => {
                self.scroll_seek.requeue(target_us);
                false
            }
            Err(error) => {
                self.scroll_seek.clear();
                self.message = Some(error.to_string());
                false
            }
        }
    }

    fn timeline_bounds(&self) -> Option<SensorTimeBounds> {
        self.controller
            .snapshot()
            .map(|snapshot| snapshot.timeline.sensor_time_range)
    }

    fn committed_range(&self) -> Option<SensorTimeRange> {
        match self
            .controller
            .snapshot()
            .map(|snapshot| snapshot.timeline.selection())
        {
            Some(Ok(selection)) => selection,
            Some(Err(_)) | None => None,
        }
    }

    pub fn selected_range(&self) -> Option<SensorTimeRange> {
        self.committed_range()
    }

    pub fn selection_error(&self) -> Option<String> {
        self.controller
            .snapshot()
            .and_then(|snapshot| snapshot.timeline.selection().err())
            .map(|error| error.to_string())
    }

    pub fn range_drag_range(&self) -> Option<SensorTimeRange> {
        let bounds = self.timeline_bounds()?;
        self.range_drag.and_then(|drag| drag.range(bounds))
    }

    pub fn displayed_cursor_fraction(&self) -> Option<f32> {
        let timeline = &self.controller.snapshot()?.timeline;
        let cursor = self
            .controller
            .displayed_cursor_us()
            .unwrap_or(timeline.cursor_us);
        Some(timeline.sensor_time_range.fraction_at(u128::from(cursor)) as f32)
    }

    pub fn selected_range_marker(&self) -> Option<(f32, f32)> {
        let bounds = self.timeline_bounds()?;
        let range = self.range_drag_range().or_else(|| self.selected_range())?;
        Some((
            bounds.fraction_at(u128::from(range.start_us)) as f32,
            bounds.fraction_at(range.end_us_exclusive) as f32,
        ))
    }

    pub fn in_point_marker(&self) -> Option<f32> {
        let timeline = &self.controller.snapshot()?.timeline;
        let in_point = timeline.in_point_us()?;
        Some(timeline.sensor_time_range.fraction_at(u128::from(in_point)) as f32)
    }

    pub fn out_point_marker(&self) -> Option<f32> {
        let timeline = &self.controller.snapshot()?.timeline;
        let out_point = timeline.out_point_us_exclusive()?;
        Some(timeline.sensor_time_range.fraction_at(out_point) as f32)
    }

    fn sensor_time_at_x(&self, x: f32) -> Result<u64, ReplayUiError> {
        let bounds = self
            .timeline_bounds()
            .ok_or(ReplayControllerError::NoTimeline)?;
        let fraction = self
            .track_geometry
            .fraction(x)
            .map_err(ReplayUiError::from)?;
        let sensor_time_us = bounds
            .sensor_time_at_fraction(fraction)
            .map_err(ReplayControllerError::from)
            .map_err(ReplayUiError::from)?;
        Ok(sensor_time_us)
    }

    pub fn begin_scrub(&mut self) -> Result<(), ReplayUiError> {
        self.controller.begin_scrub().map_err(ReplayUiError::from)?;
        self.scroll_seek.clear();
        self.message = self.controller.last_message().map(str::to_owned);
        self.drain_outbox();
        Ok(())
    }

    pub fn update_scrub(&mut self, sensor_time_us: u64) -> Result<(), ReplayUiError> {
        let result = self
            .controller
            .update_scrub(sensor_time_us)
            .map_err(ReplayUiError::from);
        if result.is_ok() {
            self.drain_outbox();
        }
        result
    }

    pub fn release_scrub(&mut self) -> Result<Option<ReplayRequestId>, ReplayUiError> {
        let result = self
            .controller
            .release_scrub()
            .map_err(ReplayUiError::from)?;
        self.message = self.controller.last_message().map(str::to_owned);
        self.drain_outbox();
        Ok(result)
    }

    pub fn cancel_scrub(&mut self) -> Result<Option<ReplayRequestId>, ReplayUiError> {
        let result = self
            .controller
            .cancel_scrub()
            .map_err(ReplayUiError::from)?;
        self.scroll_seek.clear();
        self.message = self.controller.last_message().map(str::to_owned);
        self.drain_outbox();
        Ok(result)
    }

    fn scrub_at_x(&mut self, x: f32, width: f32) -> Result<(), ReplayUiError> {
        self.set_track_geometry(0.0, width);
        let sensor_time_us = self.sensor_time_at_x(x)?;
        self.controller
            .update_scrub(sensor_time_us)
            .map_err(ReplayUiError::from)?;
        self.drain_outbox();
        Ok(())
    }

    pub fn scrub_at_track_x(&mut self, x: f32, width: f32) -> Result<(), ReplayUiError> {
        if self.track_geometry.width <= 0.0 && width > 0.0 {
            self.set_track_geometry(0.0, width);
        }
        let sensor_time_us = self.sensor_time_at_x(x)?;
        self.controller
            .update_scrub(sensor_time_us)
            .map_err(ReplayUiError::from)?;
        self.drain_outbox();
        Ok(())
    }

    pub fn handle_timeline_scrub_drag(&mut self, phase: Phase, x: f32, width: f32) {
        if width.is_finite() && width > 0.0 {
            self.track_geometry = TrackGeometry { left: 0.0, width };
        }
        match phase {
            Phase::Down => match self.controller.begin_scrub() {
                Ok(()) => {
                    self.scroll_seek.clear();
                    self.message = self.controller.last_message().map(str::to_owned);
                    if let Err(error) = self.scrub_at_x(x, width) {
                        self.message = Some(error.to_string());
                    }
                }
                Err(error) => self.message = Some(error.to_string()),
            },
            Phase::Move => {
                if self.controller.scrub_in_progress()
                    && let Err(error) = self.scrub_at_x(x, width)
                {
                    self.message = Some(error.to_string());
                }
            }
            Phase::Up => self.finish_scrub_at_x(x, width),
        }
    }

    pub fn finish_scrub_at_x(&mut self, x: f32, width: f32) {
        if !self.controller.scrub_in_progress() {
            return;
        }
        if self.controller.can_interact()
            && let Err(error) = self.scrub_at_x(x, width)
        {
            self.message = Some(error.to_string());
        }
        match self.controller.release_scrub() {
            Ok(Some(_)) => self.message = self.controller.last_message().map(str::to_owned),
            Ok(None) => {}
            Err(error) => self.message = Some(error.to_string()),
        }
        self.drain_outbox();
    }

    pub fn handle_timeline_range_drag(&mut self, phase: Phase, x: f32, width: f32) {
        if width.is_finite() && width > 0.0 {
            self.track_geometry = TrackGeometry { left: 0.0, width };
        }
        match phase {
            Phase::Down => {
                let _ = self.begin_range_drag(x, RangeDragMode::New, width);
            }
            Phase::Move => {
                let _ = self.update_range_drag(x);
            }
            Phase::Up => {
                let _ = self.finish_range_drag();
            }
        }
    }

    pub fn handle_timeline_handle_drag(
        &mut self,
        mode: RangeDragMode,
        phase: Phase,
        x: f32,
        width: f32,
    ) {
        if width.is_finite() && width > 0.0 {
            self.track_geometry = TrackGeometry { left: 0.0, width };
        }
        match phase {
            Phase::Down => {
                let _ = self.begin_range_drag(x, mode, width);
            }
            Phase::Move => {
                let _ = self.update_range_drag(x);
            }
            Phase::Up => {
                let _ = self.finish_range_drag();
            }
        }
    }

    pub fn begin_range_drag(&mut self, x: f32, mode: RangeDragMode, width: f32) -> bool {
        if width.is_finite() && width > 0.0 {
            self.track_geometry = TrackGeometry { left: 0.0, width };
        }
        let Ok(sensor_time_us) = self.sensor_time_at_x(x) else {
            return false;
        };
        let Some(drag) = RangeDragState::new(mode, sensor_time_us, self.committed_range()) else {
            return false;
        };
        self.range_drag = Some(drag);
        true
    }

    pub fn update_range_drag(&mut self, x: f32) -> bool {
        if self.range_drag.is_none() {
            return false;
        }
        let Ok(sensor_time_us) = self.sensor_time_at_x(x) else {
            return false;
        };
        let Some(drag) = self.range_drag.as_mut() else {
            return false;
        };
        drag.update(sensor_time_us);
        true
    }

    pub fn finish_range_drag(&mut self) -> Option<ReplayRequestId> {
        let drag = self.range_drag.take()?;
        let bounds = self.timeline_bounds()?;
        let current_us = drag.current_us();
        let range = drag.range(bounds);
        let result = match range {
            Some(range) => self
                .controller
                .request_select_range(range)
                .map(|id| (id, true)),
            None => self
                .controller
                .request_seek(current_us)
                .map(|id| (id, false)),
        };
        match result {
            Ok((request_id, selected)) => {
                if selected && let Err(error) = self.controller.request_set_playback_loop(true) {
                    self.message = Some(error.to_string());
                }
                self.drain_outbox();
                Some(request_id)
            }
            Err(error) => {
                self.message = Some(error.to_string());
                self.drain_outbox();
                None
            }
        }
    }

    fn scrub_fraction(&mut self, fraction: f32, width: f32) -> bool {
        if !self.controller.can_interact() || self.controller.scrub_in_progress() {
            return false;
        }
        let Some(bounds) = self.timeline_bounds() else {
            return false;
        };
        let effective_width = if width.is_finite() && width > 0.0 {
            width
        } else {
            self.track_geometry.width
        };
        if !effective_width.is_finite() || effective_width <= 0.0 {
            return false;
        }
        if !fraction.is_finite() {
            return false;
        }
        let Some(current_us) = self.controller.displayed_cursor_us() else {
            return false;
        };
        let span_us = bounds.span_us();
        if span_us == 0 {
            return true;
        }
        let base_us = self.scroll_seek.base_target_us(current_us);
        let delta_us = (f64::from(fraction) * span_us as f64).round() as i128;
        let start = i128::from(bounds.start_us);
        let end = i128::from(bounds.end_us_inclusive);
        let base = i128::from(base_us).clamp(start, end);
        let target = (base + delta_us).clamp(start, end) as u64;
        if target == base_us {
            return true;
        }
        self.scroll_seek.retain(target);
        self.advance_scroll_seek();
        self.drain_outbox();
        true
    }

    pub fn scrub_by_scroll(&mut self, dx: f32, dy: f32, track_width: f32) -> bool {
        if !self.controller.can_interact() || self.controller.scrub_in_progress() {
            return false;
        }
        let width = if track_width.is_finite() && track_width > 0.0 {
            track_width
        } else {
            self.track_geometry.width
        };
        if !width.is_finite() || width <= 0.0 || !dx.is_finite() || !dy.is_finite() {
            return false;
        }
        let forward_pixels = if dx.abs() >= dy.abs() { dx } else { -dy };
        let fraction = (forward_pixels / width).clamp(-1.0, 1.0);
        if fraction == 0.0 {
            return true;
        }
        self.scrub_fraction(fraction, width)
    }

    pub fn scrub_by_pinch(&mut self, delta: f32, track_width: f32) -> bool {
        if !self.controller.can_interact() || self.controller.scrub_in_progress() {
            return false;
        }
        if !delta.is_finite() {
            return false;
        }
        let fraction = (delta * 0.05).clamp(-1.0, 1.0);
        if fraction == 0.0 {
            return true;
        }
        self.scrub_fraction(fraction, track_width)
    }

    pub fn request_seek(&mut self, sensor_time_us: u64) -> Result<ReplayRequestId, ReplayUiError> {
        let result = self
            .controller
            .request_seek(sensor_time_us)
            .map_err(ReplayUiError::from)?;
        self.scroll_seek.clear();
        self.message = self.controller.last_message().map(str::to_owned);
        self.advance_scroll_seek();
        self.drain_outbox();
        Ok(result)
    }

    pub fn request_relative_seek(
        &mut self,
        delta_us: i64,
    ) -> Result<ReplayRequestId, ReplayUiError> {
        let result = self
            .controller
            .request_relative_seek(delta_us)
            .map_err(ReplayUiError::from)?;
        self.scroll_seek.clear();
        self.message = self.controller.last_message().map(str::to_owned);
        self.drain_outbox();
        Ok(result)
    }

    pub fn request_playback_loop(
        &mut self,
        enabled: bool,
    ) -> Result<Option<ReplayRequestId>, ReplayUiError> {
        match self.controller.request_set_playback_loop(enabled) {
            Ok(result) => {
                self.message = self.controller.last_message().map(str::to_owned);
                self.drain_outbox();
                Ok(result)
            }
            Err(error) => {
                self.message = Some(error.to_string());
                self.drain_outbox();
                Err(ReplayUiError::from(error))
            }
        }
    }

    pub fn request_toggle_playback(&mut self) -> Result<ReplayRequestId, ReplayUiError> {
        let request = self
            .controller
            .request_toggle_playback()
            .map_err(ReplayUiError::from)?;
        self.scroll_seek.clear();
        self.message = self.controller.last_message().map(str::to_owned);
        self.drain_outbox();
        Ok(request)
    }

    pub fn request_rate(&mut self, rate: f64) -> Result<ReplayRequestId, ReplayUiError> {
        let request = self
            .controller
            .request_rate(rate)
            .map_err(ReplayUiError::from)?;
        self.scroll_seek.clear();
        self.message = self.controller.last_message().map(str::to_owned);
        self.drain_outbox();
        Ok(request)
    }

    pub fn request_step_backward(&mut self) -> Result<ReplayRequestId, ReplayUiError> {
        let request = self
            .controller
            .request_step_backward()
            .map_err(ReplayUiError::from)?;
        self.scroll_seek.clear();
        self.message = self.controller.last_message().map(str::to_owned);
        self.drain_outbox();
        Ok(request)
    }

    pub fn request_step_forward(&mut self) -> Result<ReplayRequestId, ReplayUiError> {
        let request = self
            .controller
            .request_step_forward()
            .map_err(ReplayUiError::from)?;
        self.scroll_seek.clear();
        self.message = self.controller.last_message().map(str::to_owned);
        self.drain_outbox();
        Ok(request)
    }

    pub fn request_set_in_point(&mut self) -> Result<ReplayRequestId, ReplayUiError> {
        let request = self
            .controller
            .request_set_in_point()
            .map_err(ReplayUiError::from)?;
        self.scroll_seek.clear();
        self.message = self.controller.last_message().map(str::to_owned);
        self.drain_outbox();
        Ok(request)
    }

    pub fn request_set_out_point(&mut self) -> Result<ReplayRequestId, ReplayUiError> {
        let request = self
            .controller
            .request_set_out_point()
            .map_err(ReplayUiError::from)?;
        self.scroll_seek.clear();
        self.message = self.controller.last_message().map(str::to_owned);
        self.drain_outbox();
        Ok(request)
    }

    pub fn request_set_range(
        &mut self,
        range: SensorTimeRange,
    ) -> Result<ReplayRequestId, ReplayUiError> {
        let request = self
            .controller
            .request_set_range(range)
            .map_err(ReplayUiError::from)?;
        self.scroll_seek.clear();
        self.message = self.controller.last_message().map(str::to_owned);
        self.drain_outbox();
        Ok(request)
    }

    pub fn request_select_range(
        &mut self,
        range: SensorTimeRange,
    ) -> Result<ReplayRequestId, ReplayUiError> {
        let request = self
            .controller
            .request_select_range(range)
            .map_err(ReplayUiError::from)?;
        self.scroll_seek.clear();
        self.message = self.controller.last_message().map(str::to_owned);
        self.drain_outbox();
        Ok(request)
    }

    pub fn request_set_playback_loop(
        &mut self,
        enabled: bool,
    ) -> Result<Option<ReplayRequestId>, ReplayUiError> {
        self.request_playback_loop(enabled)
    }

    pub fn request_apply_filters(&mut self) -> Result<ReplayRequestId, ReplayUiError> {
        let request = self
            .controller
            .request_apply_filters()
            .map_err(ReplayUiError::from)?;
        self.message = self.controller.last_message().map(str::to_owned);
        self.drain_outbox();
        Ok(request)
    }

    pub fn request_reset_filters(&mut self) -> Result<ReplayRequestId, ReplayUiError> {
        let request = self
            .controller
            .request_reset_filters()
            .map_err(ReplayUiError::from)?;
        self.message = self.controller.last_message().map(str::to_owned);
        self.drain_outbox();
        Ok(request)
    }

    pub fn request_set_bypass(&mut self, bypassed: bool) -> Result<ReplayRequestId, ReplayUiError> {
        let request = self
            .controller
            .request_set_bypass(bypassed)
            .map_err(ReplayUiError::from)?;
        self.message = self.controller.last_message().map(str::to_owned);
        self.drain_outbox();
        Ok(request)
    }

    pub fn request_export_clip(
        &mut self,
        mode: ClipExportMode,
    ) -> Result<ReplayRequestId, ReplayUiError> {
        let request = self
            .controller
            .request_export_clip(mode)
            .map_err(ReplayUiError::from)?;
        self.message = self.controller.last_message().map(str::to_owned);
        self.drain_outbox();
        Ok(request)
    }

    pub fn request_cancel_export(&mut self) -> Result<(), ReplayUiError> {
        match self.controller.request_cancel_export() {
            Ok(()) => {
                self.message = self.controller.last_message().map(str::to_owned);
                self.drain_outbox();
                Ok(())
            }
            Err(error) => {
                self.message = Some(error.to_string());
                self.drain_outbox();
                Err(ReplayUiError::from(error))
            }
        }
    }

    pub fn begin_time_edit(&mut self) -> bool {
        if self.time_edit.is_some() || !self.controller.can_interact() {
            return false;
        }
        let Some(snapshot) = self.controller.snapshot() else {
            return false;
        };
        let bounds = snapshot.timeline.sensor_time_range;
        let cursor_us = self
            .controller
            .displayed_cursor_us()
            .unwrap_or(snapshot.timeline.cursor_us);
        let elapsed = bounds.elapsed_us(cursor_us);
        self.clear_filter_edit();
        self.timecode_edit
            .replace_text(format_editable_timecode(elapsed));
        self.time_edit = Some(TimeEditSession::default());
        self.message = Some(
            "Editing replay position. Enter seeks; Escape cancels. Use 00:01.250 or 12.5.".into(),
        );
        true
    }

    pub fn set_timecode_text(&mut self, text: &str) {
        self.timecode_edit.replace_text(text);
    }

    pub fn timecode_text(&self) -> &str {
        self.timecode_edit.text.as_str()
    }

    pub fn submit_time_edit(&mut self) -> bool {
        let Some(snapshot) = self.controller.snapshot() else {
            self.fail_time_edit("No replay timeline is ready.");
            return false;
        };
        let bounds = snapshot.timeline.sensor_time_range;
        let text = self.timecode_edit.text.clone();
        let target_us = match parse_replay_timecode(&text, bounds) {
            Ok(target_us) => target_us,
            Err(error) => {
                self.fail_time_edit(&error.to_string());
                return false;
            }
        };
        match self.controller.request_seek(target_us) {
            Ok(_) => {
                self.scroll_seek.clear();
                self.time_edit = None;
                self.message = self.controller.last_message().map(str::to_owned);
                self.advance_scroll_seek();
                self.drain_outbox();
                true
            }
            Err(error) => {
                self.fail_time_edit(&error.to_string());
                false
            }
        }
    }

    fn fail_time_edit(&mut self, message: &str) {
        if let Some(session) = self.time_edit.as_mut() {
            session.error = Some(message.to_owned());
        }
        self.message = Some(message.to_owned());
    }

    pub fn cancel_time_edit(&mut self) -> bool {
        if self.time_edit.take().is_some() {
            self.message = Some("Timecode edit cancelled.".into());
            true
        } else {
            false
        }
    }

    pub fn time_edit_error(&self) -> Option<&str> {
        self.time_edit
            .as_ref()
            .and_then(|session| session.error.as_deref())
    }

    pub fn editing_timecode(&self) -> bool {
        self.time_edit.is_some()
    }

    pub fn editing_filter(&self) -> Option<ReplayFilterField> {
        self.filter_edit.as_ref().map(|session| session.field)
    }

    pub fn filter_edit_buffer(&self) -> Option<&str> {
        self.filter_edit
            .as_ref()
            .map(|_| self.filter_edit_text.text.as_str())
    }

    pub fn set_filter_edit_text(&mut self, text: &str) {
        self.filter_edit_text.replace_text(text);
    }

    pub fn begin_filter_edit(&mut self, field: ReplayFilterField) -> bool {
        if !self.controller.can_edit_filters() || self.time_edit.is_some() {
            return false;
        }
        let Some(value) = self
            .controller
            .draft_filters()
            .and_then(|filters| filter_field_value(filters, field))
        else {
            return false;
        };
        self.filter_edit = Some(FilterEditSession { field });
        self.filter_edit_text.replace_text(value);
        self.selected_filter = Some(field.index);
        self.message = Some(format!(
            "Editing {}. Enter commits the draft; Escape cancels.",
            filter_parameter_label(field.parameter)
        ));
        true
    }

    pub fn submit_filter_edit(&mut self) -> bool {
        let Some(field) = self.filter_edit.as_ref().map(|session| session.field) else {
            return false;
        };
        let value = self.filter_edit_text.text.clone();
        match self.controller.update_filter_parameter(field, &value) {
            Ok(()) => {
                self.clear_filter_edit();
                self.message =
                    Some("Filter draft updated. Use Apply Filters to request it.".into());
                true
            }
            Err(error) => {
                self.message = Some(error.to_string());
                false
            }
        }
    }

    pub fn cancel_filter_edit(&mut self) -> bool {
        if self.filter_edit.take().is_some() {
            self.filter_edit_text.replace_text("");
            self.message = Some("Filter parameter edit cancelled.".into());
            true
        } else {
            false
        }
    }

    fn clear_filter_edit(&mut self) {
        if self.filter_edit.take().is_some() {
            self.filter_edit_text.replace_text("");
        }
    }

    pub fn text_entry_active(&self) -> bool {
        self.filter_edit.is_some() || self.time_edit.is_some()
    }

    pub fn on_key(&mut self, event: &KeyEvent) -> bool {
        if event.key == rune::Key::Escape {
            if self.cancel_time_edit() || self.cancel_filter_edit() {
                return true;
            }
            if self.controller.scrub_in_progress() {
                match self.controller.cancel_scrub() {
                    Ok(_) => {
                        self.scroll_seek.clear();
                        self.message = self.controller.last_message().map(str::to_owned);
                    }
                    Err(error) => self.message = Some(error.to_string()),
                }
                self.drain_outbox();
                return true;
            }
            if self.overlay != PanelOverlay::None {
                self.overlay = PanelOverlay::None;
                return true;
            }
        }
        if self.text_entry_active() {
            return false;
        }
        let Some(action) = shortcuts::action_for_key_event(&self.playback_shortcuts, event) else {
            return false;
        };
        self.activate_playback_shortcut(action);
        true
    }

    pub fn panel_key(&mut self, event: &KeyEvent) -> bool {
        self.on_key(event)
    }

    pub fn activate_playback_shortcut(&mut self, action: PlaybackAction) {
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
                    ReplayRate::step(rate, up).map_or(
                        Err(ReplayControllerError::InvalidParameters(if up {
                            ReplayParameterError::FastestPlaybackSpeed
                        } else {
                            ReplayParameterError::SlowestPlaybackSpeed
                        })),
                        |rate| self.controller.request_rate(rate.value()).map(|_| ()),
                    )
                }
                None => Err(ReplayControllerError::NoTimeline),
            },
        };
        match result {
            Ok(()) => {
                self.scroll_seek.clear();
                self.message = self.controller.last_message().map(str::to_owned);
            }
            Err(error) => self.message = Some(error.to_string()),
        }
        self.advance_scroll_seek();
        self.drain_outbox();
    }

    pub fn activate(&mut self, action: ReplayPanelAction) {
        let outcome = self.dispatch_action(action);
        match outcome {
            ActionOutcome::Local => {}
            ActionOutcome::Request(result) | ActionOutcome::Cancel(result) => {
                self.message = match result {
                    Ok(()) => self.controller.last_message().map(str::to_owned),
                    Err(error) => Some(error.to_string()),
                };
            }
            ActionOutcome::Draft(result) => {
                self.message = match result {
                    Ok(()) => Some("Filter draft changed. Apply Filters to use it.".into()),
                    Err(error) => Some(error.to_string()),
                };
            }
        }
        self.advance_scroll_seek();
        self.drain_outbox();
    }

    fn toggle_overlay(&mut self, overlay: PanelOverlay) {
        self.overlay = if self.overlay == overlay {
            PanelOverlay::None
        } else {
            overlay
        };
    }

    fn select_filter(&mut self, index: usize) {
        self.selected_filter = Some(index);
        self.clear_filter_edit();
        self.message = Some("Edit its parameters, then apply the draft.".into());
    }

    fn dispatch_action(&mut self, action: ReplayPanelAction) -> ActionOutcome {
        match action {
            ReplayPanelAction::SelectTimeUnit(unit) => {
                self.time_unit = unit;
                if self.overlay == PanelOverlay::TimeUnitMenu {
                    self.overlay = PanelOverlay::None;
                }
                ActionOutcome::Local
            }
            ReplayPanelAction::ToggleTimeUnitMenu => {
                self.toggle_overlay(PanelOverlay::TimeUnitMenu);
                ActionOutcome::Local
            }
            ReplayPanelAction::SelectRate(rate) => {
                if self.overlay == PanelOverlay::SpeedMenu {
                    self.overlay = PanelOverlay::None;
                }
                ActionOutcome::Request(self.controller.request_rate(rate.value()).map(|_| ()))
            }
            ReplayPanelAction::ToggleSpeedMenu => {
                self.toggle_overlay(PanelOverlay::SpeedMenu);
                ActionOutcome::Local
            }
            ReplayPanelAction::TogglePlayback => {
                ActionOutcome::Request(self.controller.request_toggle_playback().map(|_| ()))
            }
            ReplayPanelAction::SeekBackward => ActionOutcome::Request(
                self.controller
                    .request_relative_seek(-SEEK_STEP_US)
                    .map(|_| ()),
            ),
            ReplayPanelAction::SeekForward => ActionOutcome::Request(
                self.controller
                    .request_relative_seek(SEEK_STEP_US)
                    .map(|_| ()),
            ),
            ReplayPanelAction::StepBackward => {
                ActionOutcome::Request(self.controller.request_step_backward().map(|_| ()))
            }
            ReplayPanelAction::StepForward => {
                ActionOutcome::Request(self.controller.request_step_forward().map(|_| ()))
            }
            ReplayPanelAction::JumpStart => {
                let result = self
                    .controller
                    .snapshot()
                    .map(|snapshot| snapshot.timeline.sensor_time_range.start_us)
                    .ok_or(ReplayControllerError::NoTimeline)
                    .and_then(|start_us| self.controller.request_seek(start_us).map(|_| ()));
                ActionOutcome::Request(result)
            }
            ReplayPanelAction::JumpEnd => {
                let result = self
                    .controller
                    .snapshot()
                    .map(|snapshot| snapshot.timeline.sensor_time_range.last_sensor_time_us())
                    .ok_or(ReplayControllerError::NoTimeline)
                    .and_then(|end_us| self.controller.request_seek(end_us).map(|_| ()));
                ActionOutcome::Request(result)
            }
            ReplayPanelAction::SetInPoint => {
                ActionOutcome::Request(self.controller.request_set_in_point().map(|_| ()))
            }
            ReplayPanelAction::SetOutPoint => {
                ActionOutcome::Request(self.controller.request_set_out_point().map(|_| ()))
            }
            ReplayPanelAction::ClearRange => {
                let result = self
                    .controller
                    .snapshot()
                    .map(|snapshot| snapshot.timeline.sensor_time_range.as_exclusive_range())
                    .ok_or(ReplayControllerError::NoTimeline)
                    .and_then(|range| self.controller.request_set_range(range).map(|_| ()));
                if result.is_ok()
                    && let Err(error) = self.controller.request_set_playback_loop(false)
                {
                    self.message = Some(error.to_string());
                }
                ActionOutcome::Request(result)
            }
            ReplayPanelAction::ToggleLoop => {
                let result = match self.controller.effective_playback_loop() {
                    Some(enabled) => self
                        .controller
                        .request_set_playback_loop(!enabled)
                        .map(|_| ()),
                    None => Err(ReplayControllerError::NoTimeline),
                };
                ActionOutcome::Request(result)
            }
            ReplayPanelAction::SelectExportMode(mode) => {
                self.export_mode = mode;
                self.message = Some(format!("{} selected. No export requested.", mode.label()));
                ActionOutcome::Local
            }
            ReplayPanelAction::AddFilter(kind) => {
                if let Some(disabled_index) = self
                    .disabled_filters
                    .iter()
                    .position(|disabled| disabled.spec.kind() == kind)
                {
                    self.enable_filter(disabled_index);
                    return ActionOutcome::Local;
                }
                match self.controller.add_filter(kind) {
                    Ok(()) => {
                        let index = self
                            .controller
                            .draft_filters()
                            .map_or(0, |filters| filters.filters.len().saturating_sub(1));
                        self.select_filter(index);
                        self.message = Some(format!(
                            "{} added to the draft chain. Apply filters to use it.",
                            filter_kind_label(kind)
                        ));
                    }
                    Err(error) => self.message = Some(error.to_string()),
                }
                ActionOutcome::Local
            }
            ReplayPanelAction::SelectFilter(index) => {
                self.select_filter(index);
                ActionOutcome::Local
            }
            ReplayPanelAction::CloseFilterEditor => {
                self.selected_filter = None;
                self.clear_filter_edit();
                ActionOutcome::Local
            }
            ReplayPanelAction::DisableFilter(index) => {
                self.disable_filter(index);
                ActionOutcome::Local
            }
            ReplayPanelAction::EnableFilter(disabled_index) => {
                self.enable_filter(disabled_index);
                ActionOutcome::Local
            }
            ReplayPanelAction::RemoveDisabledFilter(disabled_index) => {
                self.remove_disabled_filter(disabled_index);
                ActionOutcome::Local
            }
            ReplayPanelAction::RemoveFilter(index) => {
                let result = self.controller.remove_filter(index);
                if result.is_ok() {
                    self.clear_filter_edit();
                    self.selected_filter = match self.selected_filter {
                        Some(selected) if selected == index => None,
                        Some(selected) if selected > index => Some(selected - 1),
                        other => other,
                    };
                }
                ActionOutcome::Draft(result)
            }
            ReplayPanelAction::MoveFilterUp(index) => {
                let result = self.controller.move_filter(index, true);
                if result.is_ok() {
                    self.clear_filter_edit();
                    if self.selected_filter == Some(index) {
                        self.selected_filter = Some(index.saturating_sub(1));
                    } else if self.selected_filter == Some(index.saturating_sub(1)) {
                        self.selected_filter = Some(index);
                    }
                }
                ActionOutcome::Draft(result)
            }
            ReplayPanelAction::MoveFilterDown(index) => {
                let result = self.controller.move_filter(index, false);
                if result.is_ok() {
                    self.clear_filter_edit();
                    if self.selected_filter == Some(index) {
                        self.selected_filter = Some(index + 1);
                    } else if self.selected_filter == Some(index + 1) {
                        self.selected_filter = Some(index);
                    }
                }
                ActionOutcome::Draft(result)
            }
            ReplayPanelAction::TogglePolarityOn(index) => {
                ActionOutcome::Draft(self.controller.toggle_polarity(index, true))
            }
            ReplayPanelAction::TogglePolarityOff(index) => {
                ActionOutcome::Draft(self.controller.toggle_polarity(index, false))
            }
            ReplayPanelAction::ApplyFilters => {
                ActionOutcome::Request(self.controller.request_apply_filters().map(|_| ()))
            }
            ReplayPanelAction::ResetFilters => {
                self.selected_filter = None;
                self.clear_filter_edit();
                ActionOutcome::Request(self.controller.request_reset_filters().map(|_| ()))
            }
            ReplayPanelAction::ToggleBypass => {
                let result = self
                    .controller
                    .snapshot()
                    .map(|snapshot| snapshot.filters_bypassed)
                    .ok_or(ReplayControllerError::NoTimeline)
                    .and_then(|bypassed| self.controller.request_set_bypass(!bypassed).map(|_| ()));
                ActionOutcome::Request(result)
            }
            ReplayPanelAction::ToggleSecondaryTools => {
                self.secondary_tools.toggle();
                ActionOutcome::Local
            }
            ReplayPanelAction::ToggleFilterDrawer => {
                self.filter_drawer.toggle();
                ActionOutcome::Local
            }
            ReplayPanelAction::ToggleFilterChoices => {
                self.toggle_overlay(PanelOverlay::FilterChoices);
                ActionOutcome::Local
            }
            ReplayPanelAction::ExportClip => ActionOutcome::Request(
                self.controller
                    .request_export_clip(self.export_mode)
                    .map(|_| ()),
            ),
            ReplayPanelAction::CancelExport => {
                ActionOutcome::Cancel(self.controller.request_cancel_export())
            }
            ReplayPanelAction::ToggleRerunDetails => {
                self.toggle_overlay(PanelOverlay::RerunDetails);
                ActionOutcome::Local
            }
        }
    }

    fn disable_filter(&mut self, index: usize) {
        let Some(spec) = self
            .controller
            .draft_filters()
            .and_then(|filters| filters.filters.get(index))
            .cloned()
        else {
            self.message = Some("The selected filter is no longer in the chain.".into());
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
                        filter_kind_label(kind)
                    )
                } else {
                    format!(
                        "{} turned off. Turn it on to restore it.",
                        filter_kind_label(kind)
                    )
                });
            }
            Err(error) => self.message = Some(error.to_string()),
        }
    }

    fn enable_filter(&mut self, disabled_index: usize) {
        let Some(disabled) = self.disabled_filters.get(disabled_index).cloned() else {
            self.message = Some("That turned-off filter no longer exists.".into());
            return;
        };
        let Some(filters) = self.controller.draft_filters().cloned() else {
            self.message = Some("Filter draft unavailable.".into());
            return;
        };
        if filters.filters.len() >= MAX_FILTER_COUNT {
            self.message = Some(format!(
                "The chain has {MAX_FILTER_COUNT} filters. Turn one off first."
            ));
            return;
        }
        if filters
            .filters
            .iter()
            .any(|filter| filter.kind() == disabled.spec.kind())
        {
            self.message = Some(format!(
                "{} is already in the draft chain.",
                filter_kind_label(disabled.spec.kind())
            ));
            return;
        }
        let mut chain = filters;
        let position = disabled.position.min(chain.filters.len());
        chain.filters.insert(position, disabled.spec.clone());
        match self.controller.replace_draft_filters(chain) {
            Ok(()) => {
                self.disabled_filters.remove(disabled_index);
                self.select_filter(position);
                self.message = Some(format!(
                    "{} added to the draft. Apply Filters to use it.",
                    filter_kind_label(disabled.spec.kind())
                ));
            }
            Err(error) => self.message = Some(error.to_string()),
        }
    }

    fn remove_disabled_filter(&mut self, disabled_index: usize) {
        if disabled_index >= self.disabled_filters.len() {
            self.message = Some("That turned-off filter no longer exists.".into());
            return;
        }
        let disabled = self.disabled_filters.remove(disabled_index);
        self.message = Some(format!(
            "{} removed.",
            filter_kind_label(disabled.spec.kind())
        ));
    }

    pub fn selected_filter_index(&self) -> Option<usize> {
        let count = self.controller.draft_filters()?.filters.len();
        self.selected_filter.filter(|index| *index < count)
    }

    pub fn has_filter_room(&self) -> bool {
        self.controller
            .draft_filters()
            .is_some_and(|filters| filters.filters.len() < MAX_FILTER_COUNT)
    }

    pub fn filter_kind_available(&self, kind: ReplayFilterKind) -> bool {
        self.controller
            .draft_filters()
            .is_some_and(|filters| !filters.filters.iter().any(|filter| filter.kind() == kind))
    }

    pub fn filter_validation_error(&self) -> Option<String> {
        let snapshot = self.controller.snapshot()?;
        let filters = self.controller.draft_filters()?;
        filters
            .validate(
                snapshot.timeline.sensor_time_range.as_exclusive_range(),
                snapshot.timeline.geometry,
            )
            .err()
            .map(|error| error.to_string())
    }

    pub fn filters_can_apply(&self) -> bool {
        self.controller.can_edit_filters()
            && self.controller.filters_dirty()
            && self.filter_validation_error().is_none()
    }

    pub fn export_enabled(&self) -> bool {
        if !self.can_request() {
            return false;
        }
        if self.selected_range().is_none()
            || self.host_context().export_directory.as_os_str().is_empty()
        {
            return false;
        }
        match self.export_mode {
            ClipExportMode::OriginalEvents => true,
            ClipExportMode::FilteredDerived => self.controller.snapshot().is_some_and(|snapshot| {
                !snapshot.filters.filters.is_empty() && !self.controller.filters_dirty()
            }),
        }
    }

    pub fn export_mode_hint(&self) -> Option<&'static str> {
        match self.export_mode {
            ClipExportMode::OriginalEvents => None,
            ClipExportMode::FilteredDerived if self.controller.filters_dirty() => {
                Some("Apply the filter draft first.")
            }
            ClipExportMode::FilteredDerived
                if self
                    .controller
                    .snapshot()
                    .is_none_or(|snapshot| snapshot.filters.filters.is_empty()) =>
            {
                Some("Add and apply at least one filter.")
            }
            ClipExportMode::FilteredDerived => None,
        }
    }

    pub fn export_pending(&self) -> bool {
        self.controller
            .pending_request()
            .is_some_and(|request| matches!(request.operation, ReplayOperation::ExportClip { .. }))
    }

    pub fn export_destination_text(&self) -> String {
        self.controller
            .export_destination(self.export_mode)
            .map_or_else(
                || "Set an in and out point".to_owned(),
                |path| path.display().to_string(),
            )
    }

    pub fn gate_text(&self) -> String {
        match self.controller.gate() {
            ReplayTransportGate::ReplayOnly => "Replay controls need a replay recording.".into(),
            ReplayTransportGate::LiveSession => "Replay is unavailable during live capture.".into(),
            ReplayTransportGate::LiveRecording => "Replay is unavailable while recording.".into(),
            ReplayTransportGate::Inactive if self.controller.host_context().replay_completed => {
                "Replay finished. Replay from Start to watch it again.".into()
            }
            ReplayTransportGate::Inactive => "Open a recording.".into(),
            ReplayTransportGate::Connecting => "Preparing replay…".into(),
            ReplayTransportGate::Failed => {
                "Replay could not open. Choose the recording again.".into()
            }
            ReplayTransportGate::Connected => self
                .controller
                .pending_dispatch_state()
                .map(|state| format!("{state}."))
                .or_else(|| self.controller.last_message().map(str::to_owned))
                .or_else(|| self.message.clone())
                .unwrap_or_else(|| "Replay is ready.".into()),
        }
    }

    pub fn status_text(&self) -> String {
        if let Some(message) = &self.message {
            return message.clone();
        }
        if let Some(error) = self.selection_error() {
            return error;
        }
        self.gate_text()
    }

    pub fn playback_label(&self) -> &'static str {
        let Some(snapshot) = self.controller.snapshot() else {
            return "▶ Play";
        };
        let timeline = &snapshot.timeline;
        let cursor = self
            .controller
            .displayed_cursor_us()
            .unwrap_or(timeline.cursor_us);
        if timeline.playing && timeline.playback_loop {
            "⏸ Pause"
        } else if cursor >= timeline.sensor_time_range.end_us_inclusive {
            "↻ Play Again"
        } else if timeline.playing {
            "⏸ Pause"
        } else {
            "▶ Play"
        }
    }

    pub fn selected_rate_label(&self) -> String {
        let rate = self
            .controller
            .snapshot()
            .map_or(DEFAULT_PLAYBACK_RATE, |snapshot| snapshot.timeline.rate);
        ReplayRate::ALL
            .iter()
            .find(|candidate| (rate - candidate.value()).abs() <= f64::EPSILON)
            .map_or_else(
                || format!("{rate}x"),
                |candidate| candidate.label().to_owned(),
            )
    }

    pub fn playback_loop_enabled(&self) -> bool {
        self.controller.effective_playback_loop().unwrap_or(false)
    }

    pub fn time_display_label(&self) -> String {
        self.controller.snapshot().map_or_else(
            || "Unavailable".to_owned(),
            |snapshot| {
                let bounds = snapshot.timeline.sensor_time_range;
                let cursor = self
                    .controller
                    .displayed_cursor_us()
                    .unwrap_or(snapshot.timeline.cursor_us);
                self.time_unit.format(bounds.elapsed_us(cursor))
            },
        )
    }

    pub fn duration_label(&self) -> String {
        self.controller.snapshot().map_or_else(
            || "Unavailable".to_owned(),
            |snapshot| {
                self.time_unit
                    .format(snapshot.timeline.sensor_time_range.span_us())
            },
        )
    }

    pub fn range_summary(&self) -> String {
        self.selected_range().map_or_else(
            || "Not set".to_owned(),
            |range| {
                let bounds = self.timeline_bounds();
                let start_us = u128::from(range.start_us);
                let end_us = range.end_us_exclusive;
                format!(
                    "{}–{} · length {}",
                    self.time_unit.format(
                        bounds.map_or(start_us, |bounds| bounds.elapsed_boundary_us(start_us))
                    ),
                    self.time_unit
                        .format(bounds.map_or(end_us, |bounds| bounds.elapsed_boundary_us(end_us))),
                    self.time_unit.format(end_us.saturating_sub(start_us))
                )
            },
        )
    }

    pub fn in_point_summary(&self) -> String {
        self.controller.snapshot().map_or_else(
            || "Not set".into(),
            |snapshot| {
                let Some(time) = snapshot.timeline.in_point_us() else {
                    return "Not set".into();
                };
                let elapsed = snapshot.timeline.sensor_time_range.elapsed_us(time);
                self.time_unit.format(elapsed)
            },
        )
    }

    pub fn out_point_summary(&self) -> String {
        self.controller.snapshot().map_or_else(
            || "Not set".into(),
            |snapshot| {
                let Some(time) = snapshot.timeline.out_point_us_exclusive() else {
                    return "Not set".into();
                };
                let elapsed = snapshot
                    .timeline
                    .sensor_time_range
                    .elapsed_boundary_us(time);
                format!("{} (exclusive)", self.time_unit.format(elapsed))
            },
        )
    }

    pub fn applied_filters_summary(&self) -> String {
        self.controller.snapshot().map_or_else(
            || "Unavailable".into(),
            |snapshot| {
                if snapshot.filters.filters.is_empty() {
                    "None".into()
                } else {
                    snapshot
                        .filters
                        .filters
                        .iter()
                        .map(|filter| {
                            format!(
                                "{} ({})",
                                filter_kind_label(filter.kind()),
                                filter_spec_summary(filter)
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(" → ")
                }
            },
        )
    }

    pub fn rerun_status_text(&self) -> &'static str {
        let host = self.controller.host_context();
        if host.source != Source::Replay {
            "Replay only"
        } else if host.live_session_active {
            "Locked during live capture"
        } else if host.live_recording_active {
            "Locked while recording"
        } else if host.replay_analysis_error.is_some() {
            "Replay analysis unavailable"
        } else if !host.replay_session_active {
            if host.replay_completed {
                "Replay finished"
            } else {
                "No replay open"
            }
        } else if self.controller.snapshot().is_some() {
            "Replay ready"
        } else {
            "Preparing replay"
        }
    }

    pub fn rerun_status_detail(&self) -> String {
        let host = self.controller.host_context();
        if let Some(error) = host.replay_analysis_error {
            return error;
        }
        if host.source != Source::Replay {
            return "Select a replay recording to inspect Rerun status.".into();
        }
        if !host.replay_session_active {
            return "No replay session is active.".into();
        }
        if self.controller.snapshot().is_some() {
            "Replay timeline is connected to the analysis panel.".into()
        } else {
            "Waiting for the replay analysis snapshot.".into()
        }
    }

    pub fn rerun_details_text(&self) -> String {
        let Some(snapshot) = self.controller.snapshot() else {
            return "No replay timeline is ready.".into();
        };
        let timeline = &snapshot.timeline;
        format!(
            "Source · {}\nSensor range · {}\nCursor · {}\nApplied filters · {}",
            timeline.source_path.display(),
            format_bounds(timeline.sensor_time_range),
            self.time_unit
                .format(timeline.sensor_time_range.elapsed_us(timeline.cursor_us)),
            self.applied_filters_summary()
        )
    }

    pub fn timeline_summary(&self) -> String {
        self.timeline_bounds()
            .map_or_else(|| "Sensor-time range unavailable".to_owned(), format_bounds)
    }

    pub fn scrub_latency_label(&self) -> Option<String> {
        if !self.developer_mode {
            return None;
        }
        self.controller
            .last_scrub_paint_latency()
            .map(|latency| format_duration_us(latency.as_micros()))
    }

    pub fn filter_count_lines(&self) -> (String, Vec<String>) {
        let Some(snapshot) = self.controller.snapshot() else {
            return ("Counts appear when replay connects.".into(), Vec::new());
        };
        let Some(counts) = snapshot.filter_counts.as_ref() else {
            return (
                if snapshot.filters.filters.is_empty() {
                    "No filters applied. Counts match the source.".into()
                } else {
                    "Apply the draft to measure per-filter counts.".into()
                },
                Vec::new(),
            );
        };
        if self.controller.filters_dirty() {
            return (
                "Apply the draft to measure per-filter counts.".into(),
                Vec::new(),
            );
        }
        let total = format!(
            "Applied counts · input {} · retained {} · rejected {}",
            crate::rune_ui::format_count(Some(counts.input_count), crate::rune_ui::CountUnit::None),
            crate::rune_ui::format_count(
                Some(counts.retained_count),
                crate::rune_ui::CountUnit::None
            ),
            crate::rune_ui::format_count(
                Some(counts.rejected_count),
                crate::rune_ui::CountUnit::None
            )
        );
        let stages = counts
            .stages
            .iter()
            .map(|stage| {
                format!(
                    "{} · {} kept · {} rejected",
                    filter_kind_label(stage.filter),
                    crate::rune_ui::format_count(
                        Some(stage.retained_count),
                        crate::rune_ui::CountUnit::None
                    ),
                    crate::rune_ui::format_count(
                        Some(stage.rejected_count),
                        crate::rune_ui::CountUnit::None
                    )
                )
            })
            .collect();
        (total, stages)
    }

    pub fn export_progress_text(&self) -> Option<String> {
        let progress = self.controller.export_progress()?;
        Some(format!(
            "Clip export · input {} / {} · selected {} / {} · {} decoded · {} payload",
            crate::rune_ui::format_count(
                Some(progress.input_events),
                crate::rune_ui::CountUnit::Events
            ),
            crate::rune_ui::format_count(
                Some(progress.input_triggers),
                crate::rune_ui::CountUnit::Triggers
            ),
            crate::rune_ui::format_count(
                Some(progress.selected_events),
                crate::rune_ui::CountUnit::Events
            ),
            crate::rune_ui::format_count(
                Some(progress.selected_triggers),
                crate::rune_ui::CountUnit::Triggers
            ),
            crate::rune_ui::format_binary_bytes(Some(progress.decoded_sensor_bytes)),
            crate::rune_ui::format_binary_bytes(Some(progress.output_payload_bytes))
        ))
    }

    pub fn all_filter_kinds() -> [ReplayFilterKind; 5] {
        [
            ReplayFilterKind::TemporalRange,
            ReplayFilterKind::SpatialRoi,
            ReplayFilterKind::Polarity,
            ReplayFilterKind::PerPixelRefractory,
            ReplayFilterKind::SpatiotemporalNeighbor,
        ]
    }
}

#[cfg(test)]
mod tests;
