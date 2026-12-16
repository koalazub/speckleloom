pub(crate) use crate::viewer_control::{SENSOR_MICROSECONDS, SENSOR_TIMELINE};

mod blueprint;
mod cli;
mod coverage;
mod display;
mod kinematics;
mod piezo;
mod roi;
mod stream;
#[cfg(test)]
mod tests;
mod writer;

pub use cli::run_importer;
#[cfg(test)]
pub(crate) use cli::{SourceReference, run_to_rrd};
pub(crate) use cli::{open_viewer, run_to_rrd_with_cancellation};
pub(crate) use coverage::source_application_id;
pub use coverage::{
    DisplayCoverage, MAX_DISPLAYED_EVENTS_PER_POLARITY, MAX_DISPLAYED_TRIGGER_EDGES,
    OVERVIEW_STRIDE, SourceSummary, capacity_safe_overview,
};
pub use roi::SpatialRoi;
pub(crate) use roi::{TriggerEdgeFilter, TriggerWindowSpec, list_triggers, resolve_trigger_window};
pub use stream::stream_source;
#[cfg(test)]
pub(crate) use stream::stream_source_while;
pub(crate) use writer::times;

const BATCH_ROWS: usize = 2048;
const FIRST_FLUSH_SPAN_US: u64 = 50_000;
const RAW_PLANE_TRAIL_NS: i64 = 50_000_000;
const SPACE_TIME_HALF_WINDOW_NS: i64 = 250_000_000;
const SPACE_TIME_FRAME_STEP_US: u64 = 100_000;
const SPACE_TIME_TRANSFORM_STEP_US: u64 = 10_000;
const PIPELINE_BYTES: u64 = 16 * 1024 * 1024;
