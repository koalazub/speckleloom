#[path = "replay_analysis/clip.rs"]
mod clip;
#[path = "replay_analysis/controller.rs"]
mod controller;
#[path = "replay_analysis/filter.rs"]
mod filter;
#[path = "replay_analysis/model.rs"]
mod model;
#[path = "replay_analysis/panel_state.rs"]
mod panel_state;
#[path = "replay_analysis/panel_view.rs"]
mod panel_view;
#[path = "replay_analysis/render.rs"]
mod render;
#[path = "replay_analysis/timeline.rs"]
mod timeline;

pub use self::clip::{ClipExportMode, ClipExportProgress, ClipExportReceipt, ClipInputIdentity};
#[cfg(test)]
pub use self::controller::ReplayAnalysisController;
#[cfg(test)]
pub use self::filter::{FilterParameter, ReplayFilterField};
#[cfg(test)]
pub use self::filter::{
    PerPixelRefractoryFilter, PolarityFilter, SpatiotemporalNeighborFilter, TemporalRangeFilter,
};
pub use self::filter::{
    ReplayFilterChain, ReplayFilterCounts, ReplayFilterKind, ReplayFilterSpec,
    ReplayFilterStageCounts, SpatialROIFilter,
};
pub use self::model::{
    DEFAULT_PLAYBACK_RATE, MAX_FILTER_COUNT, ReplayAnalysisOutcome, ReplayAnalysisProgressEvent,
    ReplayAnalysisReady, ReplayAnalysisRequest, ReplayAnalysisResult, ReplayAnalysisSnapshot,
    ReplayControllerError, ReplayExportCancelRequest, ReplayHostContext, ReplayOperation,
    ReplayRequestId, ReplaySessionGeneration, ReplayTimelineDescriptor, SensorGeometry,
    validate_playback_rate,
};
#[cfg(test)]
pub use self::model::{
    MAX_NEIGHBOR_RADIUS, MAX_PLAYBACK_RATE, REQUEST_CANCEL_DEADLINE, REQUEST_DISPATCH_DEADLINE,
    ReplayRate, ReplayTransportGate, SENSOR_TIME_END_EXCLUSIVE_MAX,
};
pub use self::panel_state::ReplayAnalysisPanel;
pub use self::panel_view::ReplaySectionLayout;
pub use self::timeline::{PlaybackSelection, SensorTimeBounds, SensorTimeRange};

#[cfg(test)]
pub(crate) use self::model::PlaybackIntent;

#[cfg(test)]
use self::controller::{ReplayClock, ReplayRequestState, ScrubState};
#[cfg(test)]
use self::panel_state::{Disclosure, FilterDrawerState, PanelAction, PanelOverlay, ReplayTimeUnit};
#[cfg(test)]
use self::panel_view::{
    PanelSectionPlan, TimelineCursorView, filter_count_lines, rerun_details_text,
    rerun_short_reason,
};
#[cfg(test)]
use self::timeline::{
    RangeDrag, RangeDragMode, ScrollSeekCoalescer, ScrubScrollDelta, TimecodeParseError,
    TimelineTrackGeometry, format_bounds, format_duration_us, format_range, format_relative_time,
    parse_replay_timecode, scroll_scrub_target_us,
};

#[cfg(test)]
use crate::capture_protocol::Source;
#[cfg(test)]
use crate::native_event_job;
#[cfg(test)]
use crate::playback_shortcuts::PlaybackAction;
#[cfg(test)]
use crate::ui_design;
#[cfg(test)]
use gpui::{MouseButton, ScrollDelta, ScrollEvent, px};
#[cfg(test)]
use prophesee_events::importer::{
    MAX_DISPLAYED_EVENTS_PER_POLARITY, MAX_DISPLAYED_TRIGGER_EDGES, OVERVIEW_STRIDE, SpatialRoi,
};
#[cfg(test)]
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

#[cfg(test)]
#[path = "replay_analysis/tests.rs"]
mod tests;
