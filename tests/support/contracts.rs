pub const CLIP_EXPORT_REQUIRES_OUTPUT_PATH: &str = "clip export requires an output path";
pub const REPLAY_SESSION_GENERATION_STALE: &str = "replay session generation is stale";
pub const UNKNOWN_COMMAND_KIND: &str = "unknown command kind";
pub const IN_POINT_PRECEDES_OUT_POINT: &str = "in point must precede the exclusive out point";
pub const OUT_POINT_FOLLOWS_IN_POINT: &str = "exclusive out point must follow the in point";
pub const HALF_OPEN_RANGE_INSIDE_INDEXED_RECORDING: &str =
    "half-open range must be nonempty and inside the indexed recording";
pub const FILTERED_DERIVED_REQUIRES_FILTER: &str =
    "filtered exports require at least one explicit filter";
pub const CLIP_RANGE_MUST_BE_ORDERED: &str =
    "end_sensor_time_us_exclusive must be greater than start";
pub const CLIP_SOURCE_MISSING_BENCH_METADATA: &str = "MCAP input has no bench metadata";
pub const CLIP_SOURCE_MISSING_RUN_STATS: &str = "MCAP input has no run_stats metadata";
pub const REPLAY_SOURCE_MISSING_RUN_STATS: &str = "MCAP is missing run_stats metadata";
pub const CLIP_SOURCE_MISSING_SUMMARY: &str = "MCAP summary is missing";
pub const CLIP_SOURCE_MISSING_DEVICE_ATTACHMENT: &str = "MCAP is missing its device attachment";
pub const CLIP_SOURCE_INVALID_DEVICE_ATTACHMENT: &str = "invalid device attachment:";
pub const CLIP_EXPORT_CANCELLED: &str = "clip export was cancelled";
pub const REPLAY_SOURCE_CHANGED: &str = "replay source changed";
pub const REPLAY_READ_FAILED_PREFIX: &str = "replay read failed during clip export:";
pub const RELOCATED_SOURCE_MISMATCH: &str =
    "relocated recording does not match the active replay source";
pub const RELOCATE_SOURCE_FAILED_PREFIX: &str = "replay source relocation failed:";
pub const CLIP_SOURCE_INCOMPLETE: &str = "incomplete";
