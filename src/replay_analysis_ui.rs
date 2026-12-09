use crate::context_text_input::{ContextTextInput, ContextTextInputEvent};
use crate::playback_shortcuts::{PlaybackAction, PlaybackShortcuts};
use crate::{
    backend_paths, capture_protocol::Source, context_text_input, native_event_job, ui_design,
};
use gpui::prelude::*;
use gpui::{
    Context, CursorStyle, ElementId, Entity, FocusHandle, Focusable, FontWeight, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Render, Role,
    ScrollDelta, ScrollEvent, ScrollHandle, StatefulInteractiveElement, Subscription, Window,
    canvas, div, px, relative, rems, rgb,
};
use prophesee_events::importer::{
    MAX_DISPLAYED_EVENTS_PER_POLARITY, MAX_DISPLAYED_TRIGGER_EDGES, OVERVIEW_STRIDE, SpatialRoi,
};
use std::{
    cell::Cell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

pub const SENSOR_TIME_END_EXCLUSIVE_MAX: u128 = 1_u128 << 64;
pub const MAX_SENSOR_COORDINATE: u32 = 1 << 16;
pub const MAX_SENSOR_PIXELS: u64 = 64_000_000;
pub const MAX_STATE_SENSOR_PIXELS: u64 = 2_097_152;
pub const MAX_FILTER_STATE_BYTES: u64 = 48 * 1024 * 1024;
pub const MAX_NEIGHBOR_RADIUS: u8 = 4;
pub const MAX_FILTER_COUNT: usize = 5;
pub const MAX_ACTIVITY_BINS: usize = 256;
pub const DEFAULT_PLAYBACK_RATE: f64 = 1.0;
pub const MIN_PLAYBACK_RATE: f64 = 0.1;
pub const MAX_PLAYBACK_RATE: f64 = 2.0;

const STEP_BACK_LABEL: &str = "⏮ Back";
const STEP_FORWARD_LABEL: &str = "Forward ⏭";
const SEEK_STEP_US: i64 = 5_000_000;
const SEEK_LONG_US: i64 = 10_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlaybackIntent {
    Play,
    Pause,
    PlayAgain,
}

impl PlaybackIntent {
    fn for_state(playing: bool, cursor_us: u64, end_us_inclusive: u64) -> Self {
        if cursor_us >= end_us_inclusive {
            Self::PlayAgain
        } else if playing {
            Self::Pause
        } else {
            Self::Play
        }
    }

    fn for_playback(
        playing: bool,
        playback_loop: bool,
        cursor_us: u64,
        end_us_inclusive: u64,
    ) -> Self {
        if playing && playback_loop {
            Self::Pause
        } else {
            Self::for_state(playing, cursor_us, end_us_inclusive)
        }
    }

    fn text(self) -> &'static str {
        match self {
            Self::Play => "▶ Play",
            Self::Pause => "⏸ Pause",
            Self::PlayAgain => "↻ Play Again",
        }
    }

    fn requests_playback(self) -> bool {
        !matches!(self, Self::Pause)
    }
}

fn speed_menu_label(rate_label: &str) -> String {
    format!("{rate_label} ▾")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayRate {
    Tenth,
    Quarter,
    Half,
    Normal,
    Double,
}

impl ReplayRate {
    pub const ALL: [Self; 5] = [
        Self::Tenth,
        Self::Quarter,
        Self::Half,
        Self::Normal,
        Self::Double,
    ];

    pub fn value(self) -> f64 {
        match self {
            Self::Tenth => 0.1,
            Self::Quarter => 0.25,
            Self::Half => 0.5,
            Self::Normal => 1.0,
            Self::Double => 2.0,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Tenth => "0.1x",
            Self::Quarter => "0.25x",
            Self::Half => "0.5x",
            Self::Normal => "1x",
            Self::Double => "2x",
        }
    }

    pub fn accessible_label(self) -> &'static str {
        match self {
            Self::Tenth => "Playback speed, one tenth",
            Self::Quarter => "Playback speed, one quarter",
            Self::Half => "Playback speed, half speed",
            Self::Normal => "Playback speed, normal",
            Self::Double => "Playback speed, double speed",
        }
    }

    fn element_id(self) -> &'static str {
        match self {
            Self::Tenth => "replay-speed-0-1",
            Self::Quarter => "replay-speed-0-25",
            Self::Half => "replay-speed-0-5",
            Self::Normal => "replay-speed-1",
            Self::Double => "replay-speed-2",
        }
    }

    pub fn step(rate: f64, forward: bool) -> Option<Self> {
        let index = Self::ALL
            .iter()
            .position(|candidate| (candidate.value() - rate).abs() <= f64::EPSILON)?;
        if forward {
            Self::ALL.get(index + 1).copied()
        } else {
            index
                .checked_sub(1)
                .and_then(|index| Self::ALL.get(index).copied())
        }
    }
}

pub fn validate_playback_rate(rate: f64) -> Result<f64, String> {
    if !rate.is_finite() || !(MIN_PLAYBACK_RATE..=MAX_PLAYBACK_RATE).contains(&rate) {
        return Err(format!(
            "Playback speed must be between {MIN_PLAYBACK_RATE}x and {MAX_PLAYBACK_RATE}x."
        ));
    }
    Ok(rate)
}

#[derive(Clone, Copy, Default)]
struct TimelineTrackGeometry {
    left: f32,
    width: f32,
}

impl TimelineTrackGeometry {
    fn fraction(self, x: f32) -> Result<f32, ReplayControllerError> {
        if !self.left.is_finite() || !self.width.is_finite() || self.width <= 0.0 || !x.is_finite()
        {
            return Err(ReplayControllerError::InvalidParameters(
                "The replay timeline has no usable layout bounds.".into(),
            ));
        }
        Ok(((x - self.left) / self.width).clamp(0.0, 1.0))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReplaySessionGeneration(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReplayRequestId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SensorTimeRange {
    pub start_us: u64,
    pub end_us_exclusive: u128,
}

impl SensorTimeRange {
    pub fn new(start_us: u64, end_us_exclusive: u128) -> Result<Self, ReplayControllerError> {
        if end_us_exclusive > SENSOR_TIME_END_EXCLUSIVE_MAX
            || end_us_exclusive <= u128::from(start_us)
        {
            return Err(ReplayControllerError::InvalidRange(
                "Enter a valid time range. The start must come before the end.".into(),
            ));
        }
        Ok(Self {
            start_us,
            end_us_exclusive,
        })
    }

    #[cfg(test)]
    pub fn contains(self, sensor_time_us: u64) -> bool {
        sensor_time_us >= self.start_us && u128::from(sensor_time_us) < self.end_us_exclusive
    }

    #[cfg(test)]
    pub fn contains_boundary(self, sensor_time_us: u128) -> bool {
        sensor_time_us >= u128::from(self.start_us) && sensor_time_us <= self.end_us_exclusive
    }

    pub fn includes(self, other: Self) -> bool {
        u128::from(other.start_us) >= u128::from(self.start_us)
            && other.end_us_exclusive <= self.end_us_exclusive
    }

    #[cfg(test)]
    pub fn last_sensor_time_us(self) -> u64 {
        (self.end_us_exclusive - 1) as u64
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RangeDragMode {
    New,
    MoveIn,
    MoveOut,
    Move,
}

#[derive(Clone, Copy, Debug)]
struct RangeDrag {
    mode: RangeDragMode,
    anchor_us: u64,
    current_us: u64,
    original: Option<SensorTimeRange>,
}

impl RangeDrag {
    fn range(self, bounds: SensorTimeBounds) -> Option<SensorTimeRange> {
        let last = u128::from(bounds.end_us_inclusive);
        let (start, end_inclusive) = match self.mode {
            RangeDragMode::New => (
                u128::from(self.anchor_us.min(self.current_us)),
                u128::from(self.anchor_us.max(self.current_us)),
            ),
            RangeDragMode::MoveIn => {
                let original = self.original?;
                (
                    u128::from(self.current_us).min(original.end_us_exclusive - 1),
                    original.end_us_exclusive - 1,
                )
            }
            RangeDragMode::MoveOut => {
                let original = self.original?;
                (
                    u128::from(original.start_us),
                    u128::from(self.current_us)
                        .max(u128::from(original.start_us))
                        .min(last),
                )
            }
            RangeDragMode::Move => {
                let original = self.original?;
                let span = original.end_us_exclusive - u128::from(original.start_us);
                let delta = i128::from(self.current_us) - i128::from(self.anchor_us);
                let minimum_start = i128::from(bounds.start_us);
                let maximum_start = (last + 1 - span) as i128;
                let start = (i128::from(original.start_us) + delta)
                    .clamp(minimum_start, maximum_start.max(minimum_start))
                    as u128;
                (start, start + span - 1)
            }
        };
        if end_inclusive < start || (self.mode == RangeDragMode::New && end_inclusive == start) {
            return None;
        }
        SensorTimeRange::new(start as u64, (end_inclusive + 1).min(last + 1)).ok()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlaybackSelection {
    #[default]
    Empty,
    InPoint {
        in_point_us: u64,
    },
    OutPointExclusive {
        out_point_us_exclusive: u128,
    },
    Committed(SensorTimeRange),
}

impl PlaybackSelection {
    pub fn from_endpoints(
        in_point_us: Option<u64>,
        out_point_us_exclusive: Option<u128>,
    ) -> Result<Self, ReplayControllerError> {
        match (in_point_us, out_point_us_exclusive) {
            (Some(in_point_us), Some(out_point_us_exclusive)) => Ok(Self::Committed(
                SensorTimeRange::new(in_point_us, out_point_us_exclusive).map_err(|_| {
                    ReplayControllerError::InvalidRange(
                        "The in point must come before the exclusive out point.".into(),
                    )
                })?,
            )),
            (Some(in_point_us), None) => Ok(Self::InPoint { in_point_us }),
            (None, Some(out_point_us_exclusive)) => Ok(Self::OutPointExclusive {
                out_point_us_exclusive,
            }),
            (None, None) => Ok(Self::Empty),
        }
    }

    pub fn in_point_us(self) -> Option<u64> {
        match self {
            Self::InPoint { in_point_us } => Some(in_point_us),
            Self::Committed(range) => Some(range.start_us),
            Self::Empty | Self::OutPointExclusive { .. } => None,
        }
    }

    pub fn out_point_us_exclusive(self) -> Option<u128> {
        match self {
            Self::OutPointExclusive {
                out_point_us_exclusive,
            } => Some(out_point_us_exclusive),
            Self::Committed(range) => Some(range.end_us_exclusive),
            Self::Empty | Self::InPoint { .. } => None,
        }
    }

    pub fn committed(self) -> Option<SensorTimeRange> {
        match self {
            Self::Committed(range) => Some(range),
            _ => None,
        }
    }

    pub fn validate(self, bounds: SensorTimeBounds) -> Result<(), ReplayControllerError> {
        let valid = match self {
            Self::Empty => true,
            Self::InPoint { in_point_us } => bounds.contains(in_point_us),
            Self::OutPointExclusive {
                out_point_us_exclusive,
            } => bounds.contains_boundary(out_point_us_exclusive),
            Self::Committed(range) => bounds.includes(range),
        };
        if valid {
            Ok(())
        } else {
            Err(ReplayControllerError::InvalidRange(
                "The playback selection is outside the recording.".into(),
            ))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SensorTimeBounds {
    pub start_us: u64,
    pub end_us_inclusive: u64,
}

impl SensorTimeBounds {
    pub fn new(start_us: u64, end_us_inclusive: u64) -> Result<Self, ReplayControllerError> {
        if end_us_inclusive < start_us {
            return Err(ReplayControllerError::InvalidRange(
                "Inclusive replay time bounds must be ordered.".into(),
            ));
        }
        Ok(Self {
            start_us,
            end_us_inclusive,
        })
    }

    pub fn contains(self, sensor_time_us: u64) -> bool {
        sensor_time_us >= self.start_us && sensor_time_us <= self.end_us_inclusive
    }

    pub fn contains_boundary(self, sensor_time_us: u128) -> bool {
        sensor_time_us >= u128::from(self.start_us) && sensor_time_us <= self.end_us_exclusive()
    }

    pub fn end_us_exclusive(self) -> u128 {
        u128::from(self.end_us_inclusive) + 1
    }

    pub fn span_us(self) -> u128 {
        u128::from(self.end_us_inclusive) - u128::from(self.start_us)
    }

    pub fn elapsed_us(self, sensor_time_us: u64) -> u128 {
        self.elapsed_boundary_us(u128::from(sensor_time_us))
    }

    pub fn elapsed_boundary_us(self, sensor_time_us: u128) -> u128 {
        sensor_time_us.saturating_sub(u128::from(self.start_us))
    }

    pub fn fraction_at(self, sensor_time_us: u128) -> f64 {
        let start_us = u128::from(self.start_us);
        let span_us = self.span_us();
        if span_us == 0 {
            return if sensor_time_us > start_us { 1.0 } else { 0.0 };
        }
        sensor_time_us.saturating_sub(start_us).min(span_us) as f64 / span_us as f64
    }

    pub fn sensor_time_at_fraction(self, fraction: f32) -> Result<u64, ReplayControllerError> {
        if !fraction.is_finite() {
            return Err(ReplayControllerError::InvalidParameters(
                "The replay timeline position must be finite.".into(),
            ));
        }
        let fraction = f64::from(fraction.clamp(0.0, 1.0));
        let offset_us = (self.span_us() as f64 * fraction).round() as u128;
        Ok((u128::from(self.start_us) + offset_us).min(u128::from(self.end_us_inclusive)) as u64)
    }

    pub fn as_exclusive_range(self) -> SensorTimeRange {
        SensorTimeRange {
            start_us: self.start_us,
            end_us_exclusive: self.end_us_exclusive(),
        }
    }

    pub fn includes(self, range: SensorTimeRange) -> bool {
        u128::from(range.start_us) >= u128::from(self.start_us)
            && range.end_us_exclusive <= self.end_us_exclusive()
    }

    pub fn last_sensor_time_us(self) -> u64 {
        self.end_us_inclusive
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TimecodeParseError {
    Empty,
    Negative,
    Malformed,
    FractionPrecision,
    ComponentRange,
    OutOfRange,
}

impl std::fmt::Display for TimecodeParseError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(formatter, "Enter a timecode to seek."),
            Self::Negative => write!(formatter, "Enter a replay time of zero or more."),
            Self::Malformed => write!(
                formatter,
                "Use [[HH:]MM:]SS[.fff], for example 00:01.250 or 12.5."
            ),
            Self::FractionPrecision => {
                write!(formatter, "Use at most six fractional digits.")
            }
            Self::ComponentRange => {
                write!(formatter, "Minutes and seconds must stay below 60.")
            }
            Self::OutOfRange => {
                write!(formatter, "Choose a time inside this recording.")
            }
        }
    }
}

fn parse_replay_timecode(text: &str, bounds: SensorTimeBounds) -> Result<u64, TimecodeParseError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(TimecodeParseError::Empty);
    }
    if text.starts_with('-') {
        return Err(TimecodeParseError::Negative);
    }
    if text.starts_with('+') {
        return Err(TimecodeParseError::Malformed);
    }
    let (whole, fraction) = match text.split_once('.') {
        Some((whole, fraction)) => {
            if fraction.is_empty()
                || fraction.contains('.')
                || !fraction.bytes().all(|byte| byte.is_ascii_digit())
            {
                return Err(TimecodeParseError::Malformed);
            }
            if fraction.len() > 6 {
                return Err(TimecodeParseError::FractionPrecision);
            }
            (whole, Some(fraction))
        }
        None => (text, None),
    };
    let parts = whole.split(':').collect::<Vec<_>>();
    if parts.is_empty()
        || parts.len() > 3
        || parts
            .iter()
            .any(|part| part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return Err(TimecodeParseError::Malformed);
    }
    let numbers = parts
        .iter()
        .map(|part| {
            part.parse::<u128>()
                .map_err(|_| TimecodeParseError::OutOfRange)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let (hours, minutes, seconds) = if parts.len() == 1 {
        (0, 0, numbers[0])
    } else if parts.len() == 2 {
        (0, numbers[0], numbers[1])
    } else {
        (numbers[0], numbers[1], numbers[2])
    };
    if parts.len() > 1 && (minutes >= 60 || seconds >= 60) {
        return Err(TimecodeParseError::ComponentRange);
    }
    let fraction_us = fraction.map_or(0, |digits| {
        let value = digits.parse::<u128>().unwrap_or(0);
        value * 10_u128.pow((6 - digits.len()) as u32)
    });
    let total_seconds = hours
        .checked_mul(3_600)
        .and_then(|value| value.checked_add(minutes * 60))
        .and_then(|value| value.checked_add(seconds))
        .ok_or(TimecodeParseError::OutOfRange)?;
    let total_us = total_seconds
        .checked_mul(1_000_000)
        .and_then(|value| value.checked_add(fraction_us))
        .ok_or(TimecodeParseError::OutOfRange)?;
    if total_us > bounds.span_us() {
        return Err(TimecodeParseError::OutOfRange);
    }
    Ok(bounds.start_us + total_us as u64)
}

fn format_editable_timecode(elapsed_us: u128) -> String {
    let total_seconds = elapsed_us / 1_000_000;
    let microseconds = elapsed_us % 1_000_000;
    let seconds = total_seconds % 60;
    let minutes = (total_seconds / 60) % 60;
    let hours = total_seconds / 3_600;
    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}.{microseconds:06}")
    } else {
        format!("{minutes:02}:{seconds:02}.{microseconds:06}")
    }
}

const SCROLL_PIXELS_PER_LINE: f32 = 24.0;

#[derive(Clone, Copy, Debug, PartialEq)]
enum ScrubScrollDelta {
    Pixels { x: f32, y: f32 },
    Lines { x: f32, y: f32 },
}

impl From<ScrollDelta> for ScrubScrollDelta {
    fn from(delta: ScrollDelta) -> Self {
        match delta {
            ScrollDelta::Pixels(delta) => Self::Pixels {
                x: f32::from(delta.x),
                y: f32::from(delta.y),
            },
            ScrollDelta::Lines(delta) => Self::Lines {
                x: delta.x,
                y: delta.y,
            },
        }
    }
}

fn scroll_scrub_fraction(delta: ScrubScrollDelta, track_width_px: f32) -> Option<f32> {
    if !track_width_px.is_finite() || track_width_px <= 0.0 {
        return None;
    }
    let (x, y, scale) = match delta {
        ScrubScrollDelta::Pixels { x, y } => (x, y, 1.0),
        ScrubScrollDelta::Lines { x, y } => (x, y, SCROLL_PIXELS_PER_LINE),
    };
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let forward_pixels = if x.abs() >= y.abs() { x } else { -y } * scale;
    let fraction = (forward_pixels / track_width_px).clamp(-1.0, 1.0);
    (fraction != 0.0).then_some(fraction)
}

fn scroll_scrub_target_us(
    delta: ScrubScrollDelta,
    track_width_px: f32,
    bounds: SensorTimeBounds,
    current_us: u64,
) -> Option<u64> {
    let fraction = scroll_scrub_fraction(delta, track_width_px)?;
    let span_us = bounds.span_us();
    if span_us == 0 {
        return None;
    }
    let delta_us = (f64::from(fraction) * span_us as f64).round() as i128;
    let start = i128::from(bounds.start_us);
    let end = i128::from(bounds.end_us_inclusive);
    let current = i128::from(current_us).clamp(start, end);
    let target = (current + delta_us).clamp(start, end) as u64;
    (target != current_us).then_some(target)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ScrollSeekCoalescer {
    in_flight_target_us: Option<u64>,
    latest_target_us: Option<u64>,
}

impl ScrollSeekCoalescer {
    fn base_target_us(&self, cursor_us: u64) -> u64 {
        self.latest_target_us
            .or(self.in_flight_target_us)
            .unwrap_or(cursor_us)
    }

    fn retain(&mut self, target_us: u64) {
        self.latest_target_us = Some(target_us);
    }

    fn dispatch_ready(&mut self, request_in_flight: bool, cursor_us: u64) -> Option<u64> {
        if request_in_flight || self.in_flight_target_us.is_some() {
            return None;
        }
        let target_us = self.latest_target_us.take()?;
        (target_us != cursor_us).then_some(target_us)
    }

    fn mark_dispatched(&mut self, target_us: u64) {
        self.in_flight_target_us = Some(target_us);
    }

    fn requeue(&mut self, target_us: u64) {
        self.latest_target_us = Some(target_us);
    }

    fn settle(&mut self) {
        self.in_flight_target_us = None;
    }

    fn clear(&mut self) {
        self.in_flight_target_us = None;
        self.latest_target_us = None;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SensorGeometry {
    pub width: u32,
    pub height: u32,
}

impl SensorGeometry {
    pub fn validate(self) -> Result<Self, ReplayControllerError> {
        if self.width == 0
            || self.height == 0
            || self.width > MAX_SENSOR_COORDINATE
            || self.height > MAX_SENSOR_COORDINATE
            || u64::from(self.width) * u64::from(self.height) > MAX_SENSOR_PIXELS
        {
            return Err(ReplayControllerError::InvalidParameters(
                "Sensor geometry exceeds the published 16-bit coordinate or 64-million-pixel bound.".into(),
            ));
        }
        Ok(self)
    }

    pub fn pixel_count(self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemporalRangeFilter {
    pub start_us: u64,
    pub end_us_exclusive: u128,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpatialROIFilter {
    pub x_min: u32,
    pub y_min: u32,
    pub x_max_exclusive: u32,
    pub y_max_exclusive: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolarityFilter {
    pub include_on: bool,
    pub include_off: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PerPixelRefractoryFilter {
    pub refractory_us: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpatiotemporalNeighborFilter {
    pub time_window_us: u64,
    pub radius_px: u8,
    pub min_neighbors: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayFilterSpec {
    TemporalRange(TemporalRangeFilter),
    SpatialRoi(SpatialROIFilter),
    Polarity(PolarityFilter),
    PerPixelRefractory(PerPixelRefractoryFilter),
    SpatiotemporalNeighbor(SpatiotemporalNeighborFilter),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReplayFilterChain {
    pub filters: Vec<ReplayFilterSpec>,
}

impl ReplayFilterChain {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn validate(
        &self,
        sensor_time_range: SensorTimeRange,
        geometry: SensorGeometry,
    ) -> Result<(), ReplayControllerError> {
        geometry.validate()?;
        if self.filters.len() > MAX_FILTER_COUNT {
            return Err(ReplayControllerError::InvalidParameters(format!(
                "At most {MAX_FILTER_COUNT} distinct filters are supported."
            )));
        }
        let mut seen = [false; MAX_FILTER_COUNT];
        let mut has_temporal_state = false;
        for filter in &self.filters {
            let kind = filter.kind();
            let index = kind.index();
            if seen[index] {
                return Err(ReplayControllerError::InvalidParameters(format!(
                    "{} may appear only once in the ordered filter chain.",
                    kind.label()
                )));
            }
            seen[index] = true;
            match filter {
                ReplayFilterSpec::TemporalRange(filter) => {
                    let range = SensorTimeRange::new(filter.start_us, filter.end_us_exclusive)?;
                    if !sensor_time_range.includes(range) {
                        return Err(ReplayControllerError::InvalidRange(
                            "Choose a time range inside the replay.".into(),
                        ));
                    }
                }
                ReplayFilterSpec::SpatialRoi(filter) => {
                    if filter.x_min >= filter.x_max_exclusive
                        || filter.y_min >= filter.y_max_exclusive
                        || filter.x_max_exclusive > geometry.width
                        || filter.y_max_exclusive > geometry.height
                    {
                        return Err(ReplayControllerError::InvalidParameters(
                            "The selected area must have a positive size and stay inside the sensor frame.".into(),
                        ));
                    }
                }
                ReplayFilterSpec::Polarity(_) => {}
                ReplayFilterSpec::PerPixelRefractory(filter) => {
                    if filter.refractory_us == 0 {
                        return Err(ReplayControllerError::InvalidParameters(
                            "Per-pixel refractory duration must be at least 1 microsecond.".into(),
                        ));
                    }
                    has_temporal_state = true;
                }
                ReplayFilterSpec::SpatiotemporalNeighbor(filter) => {
                    if filter.time_window_us == 0
                        || !(1..=MAX_NEIGHBOR_RADIUS).contains(&filter.radius_px)
                    {
                        return Err(ReplayControllerError::InvalidParameters(format!(
                            "Neighbor time window must be positive and radius must be 1–{MAX_NEIGHBOR_RADIUS} pixels."
                        )));
                    }
                    let radius = u64::from(filter.radius_px);
                    let neighbor_limit = (2 * radius + 1).pow(2) - 1;
                    if filter.min_neighbors == 0 || u64::from(filter.min_neighbors) > neighbor_limit
                    {
                        return Err(ReplayControllerError::InvalidParameters(format!(
                            "Minimum neighbors must be 1–{neighbor_limit} for a {}-pixel radius.",
                            filter.radius_px
                        )));
                    }
                    has_temporal_state = true;
                }
            }
        }
        if has_temporal_state {
            if geometry.pixel_count() > MAX_STATE_SENSOR_PIXELS {
                return Err(ReplayControllerError::InvalidParameters(
                    "This sensor is too large for temporal filters.".into(),
                ));
            }
            let state_bytes = geometry.pixel_count()
                * self
                    .filters
                    .iter()
                    .map(|filter| match filter {
                        ReplayFilterSpec::PerPixelRefractory(_) => 9,
                        ReplayFilterSpec::SpatiotemporalNeighbor(_) => 18,
                        _ => 0,
                    })
                    .sum::<u64>();
            if state_bytes > MAX_FILTER_STATE_BYTES {
                return Err(ReplayControllerError::InvalidParameters(format!(
                    "Temporal filter state exceeds the {MAX_FILTER_STATE_BYTES}-byte published budget."
                )));
            }
        }
        Ok(())
    }

    pub fn kind_order(&self) -> Vec<ReplayFilterKind> {
        self.filters.iter().map(ReplayFilterSpec::kind).collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayFilterKind {
    TemporalRange,
    SpatialRoi,
    Polarity,
    PerPixelRefractory,
    SpatiotemporalNeighbor,
}

impl ReplayFilterKind {
    fn index(self) -> usize {
        match self {
            Self::TemporalRange => 0,
            Self::SpatialRoi => 1,
            Self::Polarity => 2,
            Self::PerPixelRefractory => 3,
            Self::SpatiotemporalNeighbor => 4,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::TemporalRange => "Temporal range",
            Self::SpatialRoi => "Spatial ROI",
            Self::Polarity => "Polarity",
            Self::PerPixelRefractory => "Per-pixel refractory",
            Self::SpatiotemporalNeighbor => "Spatiotemporal neighbor",
        }
    }

    fn add_element_id(self) -> &'static str {
        match self {
            Self::TemporalRange => "replay-filter-add-temporal-range",
            Self::SpatialRoi => "replay-filter-add-roi",
            Self::Polarity => "replay-filter-add-polarity",
            Self::PerPixelRefractory => "replay-filter-add-refractory",
            Self::SpatiotemporalNeighbor => "replay-filter-add-neighbor",
        }
    }
}

impl ReplayFilterSpec {
    pub fn kind(&self) -> ReplayFilterKind {
        match self {
            Self::TemporalRange(_) => ReplayFilterKind::TemporalRange,
            Self::SpatialRoi(_) => ReplayFilterKind::SpatialRoi,
            Self::Polarity(_) => ReplayFilterKind::Polarity,
            Self::PerPixelRefractory(_) => ReplayFilterKind::PerPixelRefractory,
            Self::SpatiotemporalNeighbor(_) => ReplayFilterKind::SpatiotemporalNeighbor,
        }
    }

    fn summary(&self) -> String {
        match self {
            Self::TemporalRange(filter) => {
                format!("[{}, {}) µs", filter.start_us, filter.end_us_exclusive)
            }
            Self::SpatialRoi(filter) => format!(
                "X [{}, {}) · Y [{}, {}) px",
                filter.x_min, filter.x_max_exclusive, filter.y_min, filter.y_max_exclusive
            ),
            Self::Polarity(filter) => match (filter.include_on, filter.include_off) {
                (true, true) => "ON and OFF".into(),
                (true, false) => "ON only".into(),
                (false, true) => "OFF only".into(),
                (false, false) => "No polarity".into(),
            },
            Self::PerPixelRefractory(filter) => format!("{} µs", filter.refractory_us),
            Self::SpatiotemporalNeighbor(filter) => format!(
                "{} µs · radius {} px · at least {} neighbors",
                filter.time_window_us, filter.radius_px, filter.min_neighbors
            ),
        }
    }
}

fn filter_parameters(kind: ReplayFilterKind) -> &'static [FilterParameter] {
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayFilterStageCounts {
    pub filter: ReplayFilterKind,
    pub input_count: u64,
    pub retained_count: u64,
    pub rejected_count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayFilterCounts {
    pub input_count: u64,
    pub retained_count: u64,
    pub rejected_count: u64,
    pub stages: Vec<ReplayFilterStageCounts>,
}

impl ReplayFilterCounts {
    fn validate(&self, chain: &ReplayFilterChain) -> Result<(), ReplayControllerError> {
        if self.input_count.checked_sub(self.retained_count) != Some(self.rejected_count)
            || self.stages.len() != chain.filters.len()
        {
            return Err(ReplayControllerError::InvalidSnapshot(
                "Filter rejection totals do not reconcile with retained counts or the active chain.".into(),
            ));
        }
        let mut expected_input = self.input_count;
        let mut stage_rejected = 0_u64;
        for (stage, filter) in self.stages.iter().zip(&chain.filters) {
            if stage.filter != filter.kind()
                || stage.input_count != expected_input
                || stage.input_count.checked_sub(stage.retained_count) != Some(stage.rejected_count)
            {
                return Err(ReplayControllerError::InvalidSnapshot(
                    "Per-filter input, retained, rejected, or order values do not reconcile."
                        .into(),
                ));
            }
            expected_input = stage.retained_count;
            stage_rejected = stage_rejected
                .checked_add(stage.rejected_count)
                .ok_or_else(|| {
                    ReplayControllerError::InvalidSnapshot(
                        "Per-filter rejection count overflowed.".into(),
                    )
                })?;
        }
        if expected_input != self.retained_count || stage_rejected != self.rejected_count {
            return Err(ReplayControllerError::InvalidSnapshot(
                "Per-filter rejection counts do not sum to the total result.".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReplayTimelineDescriptor {
    pub source_path: PathBuf,
    pub sensor_time_range: SensorTimeBounds,
    pub cursor_us: u64,
    pub playing: bool,
    pub playback_loop: bool,
    pub playback: PlaybackSelection,
    pub previous_step_target_us: Option<u64>,
    pub next_step_target_us: Option<u64>,
    pub geometry: SensorGeometry,
    pub rate: f64,
    pub activity_on: Vec<u32>,
    pub activity_off: Vec<u32>,
}

impl ReplayTimelineDescriptor {
    pub fn in_point_us(&self) -> Option<u64> {
        self.playback.in_point_us()
    }

    pub fn out_point_us_exclusive(&self) -> Option<u128> {
        self.playback.out_point_us_exclusive()
    }

    pub fn loop_bounds(&self) -> Option<(u64, u64)> {
        if !self.playback_loop {
            return None;
        }
        let start_us = self
            .in_point_us()
            .unwrap_or(self.sensor_time_range.start_us)
            .clamp(
                self.sensor_time_range.start_us,
                self.sensor_time_range.end_us_inclusive,
            );
        let end_us = self
            .out_point_us_exclusive()
            .map(|end| end.saturating_sub(1).min(u128::from(u64::MAX)) as u64)
            .unwrap_or(self.sensor_time_range.end_us_inclusive)
            .clamp(start_us, self.sensor_time_range.end_us_inclusive);
        Some((start_us, end_us))
    }

    pub fn selection(&self) -> Result<Option<SensorTimeRange>, ReplayControllerError> {
        let Some(range) = self.playback.committed() else {
            return Ok(None);
        };
        if !self.sensor_time_range.includes(range) {
            return Err(ReplayControllerError::InvalidRange(
                "Choose a range inside the replay.".into(),
            ));
        }
        Ok(Some(range))
    }

    pub fn validate(&self) -> Result<(), ReplayControllerError> {
        SensorTimeBounds::new(
            self.sensor_time_range.start_us,
            self.sensor_time_range.end_us_inclusive,
        )?;
        self.geometry.validate()?;
        if validate_playback_rate(self.rate).is_err()
            || self.activity_on.len() != self.activity_off.len()
            || self.activity_on.len() > MAX_ACTIVITY_BINS
            || self.source_path.as_os_str().is_empty()
            || !self.sensor_time_range.contains(self.cursor_us)
            || self.playback.validate(self.sensor_time_range).is_err()
            || self.previous_step_target_us.is_some_and(|time| {
                !self.sensor_time_range.contains(time) || time >= self.cursor_us
            })
            || self.next_step_target_us.is_some_and(|time| {
                !self.sensor_time_range.contains(time) || time <= self.cursor_us
            })
        {
            return Err(ReplayControllerError::InvalidSnapshot(
                "This recording's timeline is unavailable. Try opening it again.".into(),
            ));
        }
        self.selection()?;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReplayAnalysisSnapshot {
    pub timeline: ReplayTimelineDescriptor,
    pub filters: ReplayFilterChain,
    pub filters_bypassed: bool,
    pub filter_counts: Option<ReplayFilterCounts>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReplayAnalysisReady {
    pub generation: ReplaySessionGeneration,
    pub snapshot: ReplayAnalysisSnapshot,
}

impl ReplayAnalysisSnapshot {
    pub fn validate(&self) -> Result<(), ReplayControllerError> {
        self.timeline.validate()?;
        self.filters.validate(
            self.timeline.sensor_time_range.as_exclusive_range(),
            self.timeline.geometry,
        )?;
        if let Some(counts) = &self.filter_counts {
            counts.validate(&self.filters)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipExportMode {
    OriginalEvents,
    FilteredDerived,
}

impl ClipExportMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::OriginalEvents => "Original events",
            Self::FilteredDerived => "Filtered derived",
        }
    }

    pub fn producer_clip_type(self) -> &'static str {
        match self {
            Self::OriginalEvents => "original_unfiltered",
            Self::FilteredDerived => "derived_filtered",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipInputIdentity {
    pub path: PathBuf,
    pub device: u64,
    pub inode: u64,
    pub size_bytes: u64,
    pub modified_ns: u64,
    pub capture_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipExportProgress {
    pub input_events: u64,
    pub input_triggers: u64,
    pub selected_events: u64,
    pub selected_triggers: u64,
    pub decoded_sensor_bytes: u64,
    pub output_payload_bytes: u64,
}

impl ClipExportProgress {
    fn is_valid_after(&self, previous: Option<&Self>) -> bool {
        let previous = previous.cloned().unwrap_or_default();
        self.selected_events <= self.input_events
            && self.selected_triggers <= self.input_triggers
            && self.input_events >= previous.input_events
            && self.input_triggers >= previous.input_triggers
            && self.selected_events >= previous.selected_events
            && self.selected_triggers >= previous.selected_triggers
            && self.decoded_sensor_bytes >= previous.decoded_sensor_bytes
            && self.output_payload_bytes >= previous.output_payload_bytes
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayAnalysisProgressEvent {
    pub generation: ReplaySessionGeneration,
    pub request_id: ReplayRequestId,
    pub progress: ClipExportProgress,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayExportCancelRequest {
    pub generation: ReplaySessionGeneration,
    pub export_request_id: ReplayRequestId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipExportReceipt {
    pub input_identity: ClipInputIdentity,
    pub output_path: PathBuf,
    pub start_sensor_time_us: u64,
    pub end_sensor_time_us_exclusive: u128,
    pub clip_type: ClipExportMode,
    pub events_written: u64,
    pub triggers_written: u64,
    pub decoded_sensor_bytes: u64,
    pub output_payload_bytes: u64,
    pub output_file_bytes: u64,
    pub applied_filters_json: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ReplayOperation {
    SetPlayback {
        playing: bool,
    },
    SetRate {
        rate: f64,
    },
    Seek {
        sensor_time_us: u64,
        reset_temporal_state: bool,
    },
    StepBackward {
        from_sensor_time_us: u64,
        to_sensor_time_us: u64,
        reset_temporal_state: bool,
    },
    StepForward {
        from_sensor_time_us: u64,
        to_sensor_time_us: u64,
        reset_temporal_state: bool,
    },
    SetInPoint {
        sensor_time_us: u64,
    },
    SetOutPoint {
        end_us_exclusive: u128,
    },
    SetRange {
        range: SensorTimeRange,
    },
    SelectRange {
        range: SensorTimeRange,
    },
    SetFilters {
        filters: ReplayFilterChain,
        preserve_original_events: bool,
        reset_temporal_state: bool,
    },
    SetBypass {
        bypassed: bool,
        preserve_original_events: bool,
        reset_temporal_state: bool,
    },
    ResetFilters {
        preserve_original_events: bool,
        reset_temporal_state: bool,
    },
    ExportClip {
        range: SensorTimeRange,
        mode: ClipExportMode,
        filter_specs: ReplayFilterChain,
        output_path: PathBuf,
        source_generation: ReplaySessionGeneration,
    },
    RelocateSource {
        path: PathBuf,
    },
    SetPlaybackLoop {
        enabled: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReplayAnalysisRequest {
    pub generation: ReplaySessionGeneration,
    pub request_id: ReplayRequestId,
    pub input_path: PathBuf,
    pub operation: ReplayOperation,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ReplayAnalysisOutcome {
    Applied {
        snapshot: ReplayAnalysisSnapshot,
        temporal_state_reset: bool,
    },
    Rejected(String),
    Exported(ClipExportReceipt),
    ExportFailed(String),
    ExportCancelled(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReplayAnalysisResult {
    pub generation: ReplaySessionGeneration,
    pub request_id: ReplayRequestId,
    pub outcome: ReplayAnalysisOutcome,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayControllerError {
    ReplayOnly,
    LiveSessionLocked,
    LiveRecordingLocked,
    TransportUnavailable,
    RequestPending,
    NoTimeline,
    InvalidRange(String),
    InvalidParameters(String),
    InvalidSnapshot(String),
    NoSelection,
    NoChanges,
    NoExportPending,
    RequestSequenceExhausted,
}

impl std::fmt::Display for ReplayControllerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ReplayOnly => write!(formatter, "Replay is available only for recordings."),
            Self::LiveSessionLocked => {
                write!(formatter, "Replay is unavailable during live capture.")
            }
            Self::LiveRecordingLocked => {
                write!(formatter, "Replay is unavailable while recording.")
            }
            Self::TransportUnavailable => write!(formatter, "Replay is not connected."),
            Self::RequestPending => write!(formatter, "A replay change is already in progress."),
            Self::NoTimeline => {
                write!(formatter, "No replay timeline is ready.")
            }
            Self::InvalidRange(message)
            | Self::InvalidParameters(message)
            | Self::InvalidSnapshot(message) => formatter.write_str(message),
            Self::NoSelection => write!(
                formatter,
                "Select both in and out points before exporting a clip."
            ),
            Self::NoChanges => write!(formatter, "No unapplied filter changes."),
            Self::NoExportPending => write!(formatter, "No clip export is running."),
            Self::RequestSequenceExhausted => write!(
                formatter,
                "Too many replay requests in this session. Restart replay."
            ),
        }
    }
}

impl std::error::Error for ReplayControllerError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayHostContext {
    pub source: Source,
    pub live_session_active: bool,
    pub live_recording_active: bool,
    pub replay_session_active: bool,
    pub replay_completed: bool,
    pub source_generation: Option<u64>,
    pub replay_analysis_error: Option<String>,
    pub export_directory: PathBuf,
    pub recording_active: bool,
}

impl Default for ReplayHostContext {
    fn default() -> Self {
        Self {
            source: Source::Camera,
            live_session_active: false,
            live_recording_active: false,
            replay_session_active: false,
            source_generation: None,
            replay_analysis_error: None,
            replay_completed: false,
            export_directory: PathBuf::new(),
            recording_active: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayTransportGate {
    ReplayOnly,
    LiveSession,
    LiveRecording,
    Inactive,
    Connecting,
    Failed,
    Connected,
}

pub const REQUEST_DISPATCH_DEADLINE: Duration = Duration::from_secs(5);
pub const REQUEST_RESULT_DEADLINE: Duration = Duration::from_secs(30);
pub const REQUEST_CANCEL_DEADLINE: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq)]
enum ExportCancelState {
    NotRequested,
    Outbound(ReplayExportCancelRequest),
    Sent { deadline: Instant },
}

#[derive(Clone, Debug)]
struct InFlightRequest {
    request: ReplayAnalysisRequest,
    deadline: Instant,
    export_cancel: ExportCancelState,
}

#[derive(Clone, Debug, Default)]
enum ReplayRequestState {
    #[default]
    Idle,
    Queued(InFlightRequest),
    Dispatching(InFlightRequest),
    Awaiting(InFlightRequest),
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
            Self::Queued(inflight) | Self::Dispatching(inflight) | Self::Awaiting(inflight) => {
                Some(inflight)
            }
            Self::Idle | Self::TimedOut { .. } | Self::Failed { .. } => None,
        }
    }

    fn request(&self) -> Option<&ReplayAnalysisRequest> {
        self.inflight().map(|inflight| &inflight.request)
    }

    fn terminal(&self) -> Option<(&ReplayAnalysisRequest, &str)> {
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
        let cancel = match &inflight.export_cancel {
            ExportCancelState::Sent { deadline } => Some(*deadline),
            ExportCancelState::NotRequested | ExportCancelState::Outbound(_) => None,
        };
        Some(cancel.map_or(inflight.deadline, |cancel| cancel.min(inflight.deadline)))
    }

    fn queue(&mut self, request: ReplayAnalysisRequest, now: Instant) {
        *self = Self::Queued(InFlightRequest {
            request,
            deadline: now + REQUEST_DISPATCH_DEADLINE,
            export_cancel: ExportCancelState::NotRequested,
        });
    }

    fn take_requests(&mut self, now: Instant) -> Vec<ReplayAnalysisRequest> {
        let Self::Queued(inflight) = self else {
            return Vec::new();
        };
        let request = inflight.request.clone();
        inflight.deadline = now + REQUEST_DISPATCH_DEADLINE;
        *self = Self::Dispatching(inflight.clone());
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
        inflight.deadline = now + REQUEST_RESULT_DEADLINE;
        *self = Self::Awaiting(inflight.clone());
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
        let Self::Awaiting(inflight) = self else {
            return None;
        };
        if inflight.request.generation != generation || inflight.request.request_id != request_id {
            return None;
        }
        let request = inflight.request.clone();
        *self = Self::Idle;
        Some(request)
    }

    fn extend_for_progress(
        &mut self,
        generation: ReplaySessionGeneration,
        request_id: ReplayRequestId,
        now: Instant,
    ) -> bool {
        let Self::Awaiting(inflight) = self else {
            return false;
        };
        if inflight.request.generation != generation || inflight.request.request_id != request_id {
            return false;
        }
        inflight.deadline = now + REQUEST_RESULT_DEADLINE;
        true
    }

    fn export_cancel_requested(&self) -> bool {
        matches!(
            self,
            Self::Awaiting(InFlightRequest {
                export_cancel: ExportCancelState::Outbound(_) | ExportCancelState::Sent { .. },
                ..
            })
        )
    }

    fn can_cancel_export(&self) -> bool {
        matches!(
            self,
            Self::Awaiting(inflight)
                if matches!(&inflight.request.operation, ReplayOperation::ExportClip { .. })
                    && inflight.export_cancel == ExportCancelState::NotRequested
        )
    }

    fn export_request_is_awaiting(&self) -> bool {
        matches!(
            self,
            Self::Awaiting(inflight)
                if matches!(&inflight.request.operation, ReplayOperation::ExportClip { .. })
        )
    }

    fn awaiting_export(
        &self,
        generation: ReplaySessionGeneration,
        request_id: ReplayRequestId,
    ) -> bool {
        matches!(
            self,
            Self::Awaiting(inflight)
                if inflight.request.generation == generation
                    && inflight.request.request_id == request_id
                    && matches!(&inflight.request.operation, ReplayOperation::ExportClip { .. })
        )
    }

    fn request_export_cancel(&mut self) -> Option<ReplayExportCancelRequest> {
        let Self::Awaiting(inflight) = self else {
            return None;
        };
        if !matches!(
            &inflight.request.operation,
            ReplayOperation::ExportClip { .. }
        ) || inflight.export_cancel != ExportCancelState::NotRequested
        {
            return None;
        }
        let request = ReplayExportCancelRequest {
            generation: inflight.request.generation,
            export_request_id: inflight.request.request_id,
        };
        inflight.export_cancel = ExportCancelState::Outbound(request.clone());
        Some(request)
    }

    fn take_export_cancel_requests(&mut self, now: Instant) -> Vec<ReplayExportCancelRequest> {
        let Self::Awaiting(inflight) = self else {
            return Vec::new();
        };
        let ExportCancelState::Outbound(request) = &inflight.export_cancel else {
            return Vec::new();
        };
        let request = request.clone();
        inflight.export_cancel = ExportCancelState::Sent {
            deadline: now + REQUEST_CANCEL_DEADLINE,
        };
        vec![request]
    }

    fn expire_export_cancel(&mut self, now: Instant) -> Option<String> {
        let Self::Awaiting(inflight) = self else {
            return None;
        };
        let ExportCancelState::Sent { deadline } = inflight.export_cancel else {
            return None;
        };
        if now < deadline {
            return None;
        }
        inflight.export_cancel = ExportCancelState::NotRequested;
        Some(format!(
            "Clip export cancellation was not acknowledged within {} s. Cancel it again.",
            REQUEST_CANCEL_DEADLINE.as_secs()
        ))
    }

    fn cancel_delivery_failed(
        &mut self,
        generation: ReplaySessionGeneration,
        request_id: ReplayRequestId,
    ) -> bool {
        let Self::Awaiting(inflight) = self else {
            return false;
        };
        if inflight.request.generation != generation
            || inflight.request.request_id != request_id
            || !matches!(
                &inflight.request.operation,
                ReplayOperation::ExportClip { .. }
            )
            || !matches!(
                &inflight.export_cancel,
                ExportCancelState::Outbound(_) | ExportCancelState::Sent { .. }
            )
        {
            return false;
        }
        inflight.export_cancel = ExportCancelState::NotRequested;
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
struct ScrubSeekWait {
    request_id: ReplayRequestId,
    target_us: u64,
    painted_after_sequence: u64,
    result_accepted: bool,
    target_frame_painted: bool,
    requested_at: Instant,
}

#[derive(Clone, Debug)]
struct ScrubSession {
    initial_us: u64,
    target_us: u64,
    resume_playback: bool,
    pending: Option<ScrubSeekWait>,
    painting: Option<ScrubSeekWait>,
}

#[derive(Clone, Debug, Default)]
enum ScrubState {
    #[default]
    Idle,
    Dragging(ScrubSession),
    Released(ScrubSession),
    Settling {
        painting: ScrubSeekWait,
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

    fn pending(&self) -> Option<&ScrubSeekWait> {
        self.session().and_then(|session| session.pending.as_ref())
    }

    fn target_us(&self) -> Option<u64> {
        self.session().map(|session| session.target_us)
    }

    fn in_progress(&self) -> bool {
        matches!(self, Self::Dragging(_) | Self::Released(_) | Self::Resuming)
    }
}

#[derive(Clone, Copy, Debug)]
struct PlaybackCursorClock {
    anchor_sensor_time_us: u64,
    anchored_at: Instant,
    rate: f64,
}

impl PlaybackCursorClock {
    fn cursor_us(
        self,
        now: Instant,
        bounds: SensorTimeBounds,
        loop_bounds: Option<(u64, u64)>,
    ) -> u64 {
        let advance_us = (now.saturating_duration_since(self.anchored_at).as_micros() as f64
            * self.rate)
            .round()
            .max(0.0) as u128;
        if let Some((start_us, end_us)) = loop_bounds {
            if end_us <= start_us {
                return start_us;
            }
            let span_us = u128::from(end_us - start_us) + 1;
            let anchor = self.anchor_sensor_time_us.clamp(start_us, end_us);
            let offset = (u128::from(anchor - start_us).saturating_add(advance_us)) % span_us;
            return (u128::from(start_us) + offset) as u64;
        }
        u128::from(self.anchor_sensor_time_us)
            .saturating_add(advance_us)
            .min(u128::from(bounds.end_us_inclusive)) as u64
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StepDirection {
    Backward,
    Forward,
}

#[derive(Clone, Debug, Default)]
pub struct ReplayAnalysisController {
    host: ReplayHostContext,
    connected: Option<(ReplaySessionGeneration, ReplayAnalysisSnapshot)>,
    draft_filters: Option<ReplayFilterChain>,
    request: ReplayRequestState,
    export_progress: Option<ClipExportProgress>,
    next_request_id: u64,
    scrub: ScrubState,
    seek_settle_target_us: Option<u64>,
    playback_cursor_clock: Option<PlaybackCursorClock>,
    step_after_pause: Option<StepDirection>,
    last_painted_preview_sequence: Option<u64>,
    painted_cursor_us: Option<u64>,
    last_scrub_paint_latency: Option<Duration>,
    pending_relocation: Option<PathBuf>,
    pending_playback_loop: Option<bool>,
    last_message: Option<String>,
}

impl ReplayAnalysisController {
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
        self.displayed_cursor_us_at(Instant::now())
    }

    pub(crate) fn playback_intent(&self) -> Option<PlaybackIntent> {
        self.playback_intent_at(Instant::now())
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
        let Some(timeline) = self.snapshot().map(|snapshot| snapshot.timeline.clone()) else {
            self.playback_cursor_clock = None;
            return;
        };
        if !timeline.playing {
            self.playback_cursor_clock = None;
            return;
        }
        if self
            .playback_cursor_clock
            .is_none_or(|clock| clock.rate != timeline.rate)
        {
            self.reset_playback_cursor_at(now);
        }
    }

    fn reset_playback_cursor_at(&mut self, now: Instant) {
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
            self.reset_playback_cursor_at(Instant::now());
        }
    }

    pub fn accept_timeline(
        &mut self,
        generation: ReplaySessionGeneration,
        snapshot: ReplayAnalysisSnapshot,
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
                        "Stop replay before opening another recording.".into(),
                    ));
                }
                let preserve_dirty_draft = self.filters_dirty();
                let applied_filters = snapshot.filters.clone();
                self.connected = Some((generation, snapshot));
                if !preserve_dirty_draft {
                    self.draft_filters = Some(applied_filters);
                }
                self.reset_playback_cursor_at(Instant::now());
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
        self.reset_playback_cursor_at(Instant::now());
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
        self.accept_timeline(generation, snapshot)
    }

    pub fn begin_scrub(&mut self) -> Result<(), ReplayControllerError> {
        self.ensure_action_available()?;
        let cursor_us = self
            .displayed_cursor_us()
            .ok_or(ReplayControllerError::NoTimeline)?;
        let timeline = self
            .snapshot()
            .ok_or(ReplayControllerError::NoTimeline)?
            .timeline
            .clone();
        self.scrub = ScrubState::Dragging(ScrubSession {
            initial_us: cursor_us,
            target_us: cursor_us,
            resume_playback: timeline.playing,
            pending: None,
            painting: None,
        });
        self.last_scrub_paint_latency = None;
        self.last_message = None;
        self.seek_settle_target_us = None;
        self.playback_cursor_clock = None;
        if timeline.playing {
            self.queue(ReplayOperation::SetPlayback { playing: false })?;
        }
        Ok(())
    }

    pub fn update_scrub(&mut self, sensor_time_us: u64) -> Result<(), ReplayControllerError> {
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
                "The play position is outside the recording.".into(),
            ));
        }
        match &self.scrub {
            ScrubState::Idle => {
                return Err(ReplayControllerError::InvalidParameters(
                    "Drag the timeline to choose a position.".into(),
                ));
            }
            ScrubState::Released(_) | ScrubState::Settling { .. } | ScrubState::Resuming => {
                return Err(ReplayControllerError::InvalidParameters(
                    "The timeline drag has already been released.".into(),
                ));
            }
            ScrubState::Dragging(_) => {}
        }
        let mut queue_seek = false;
        if let ScrubState::Dragging(session) = &mut self.scrub {
            session.target_us = sensor_time_us;
            if let Some(inflight) = self.request.queued_mut()
                && matches!(inflight.request.operation, ReplayOperation::Seek { .. })
            {
                inflight.request.operation = ReplayOperation::Seek {
                    sensor_time_us,
                    reset_temporal_state: true,
                };
                if let Some(pending) = session.pending.as_mut() {
                    pending.target_us = sensor_time_us;
                }
            } else if session.pending.is_none() {
                queue_seek = true;
            }
        }
        if queue_seek {
            self.queue_scrub_seek()?;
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
        Ok(self.advance_scrub()?.or(pending_request_id))
    }

    pub fn cancel_scrub(&mut self) -> Result<Option<ReplayRequestId>, ReplayControllerError> {
        self.ensure_source_context()?;
        if self.connected.is_none() {
            return Err(ReplayControllerError::TransportUnavailable);
        }
        let session = match &mut self.scrub {
            ScrubState::Dragging(session) | ScrubState::Released(session) => session,
            ScrubState::Idle | ScrubState::Settling { .. } | ScrubState::Resuming => {
                return Ok(None);
            }
        };
        let target_us = session.initial_us;
        session.target_us = target_us;
        if let Some(inflight) = self.request.queued_mut()
            && matches!(inflight.request.operation, ReplayOperation::Seek { .. })
        {
            inflight.request.operation = ReplayOperation::Seek {
                sensor_time_us: target_us,
                reset_temporal_state: true,
            };
            if let Some(pending) = session.pending.as_mut() {
                pending.target_us = target_us;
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
        Ok(self.advance_scrub()?.or(pending_request_id))
    }

    pub fn preview_frame_painted(&mut self, sequence: u64, sensor_time_us: u64) -> bool {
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
            let now = Instant::now();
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
        self.acknowledge_scrub_paint() || cursor_changed
    }

    fn mark_scrub_paint(&mut self, sequence: u64, sensor_time_us: u64) {
        let mark = |wait: &mut ScrubSeekWait| {
            if sequence > wait.painted_after_sequence && sensor_time_us == wait.target_us {
                wait.target_frame_painted = true;
            }
        };
        match &mut self.scrub {
            ScrubState::Dragging(session) | ScrubState::Released(session) => {
                if let Some(pending) = session.pending.as_mut() {
                    mark(pending);
                }
                if let Some(painting) = session.painting.as_mut() {
                    mark(painting);
                }
            }
            ScrubState::Settling { painting, .. } => mark(painting),
            ScrubState::Idle | ScrubState::Resuming => {}
        }
    }

    fn acknowledge_scrub_paint(&mut self) -> bool {
        enum ScrubPaintOwner {
            Session,
            Settling,
        }

        let observation = match &self.scrub {
            ScrubState::Dragging(session) | ScrubState::Released(session) => session
                .painting
                .as_ref()
                .filter(|painting| painting.result_accepted && painting.target_frame_painted)
                .map(|painting| (ScrubPaintOwner::Session, painting.requested_at.elapsed())),
            ScrubState::Settling { painting, .. } => (painting.result_accepted
                && painting.target_frame_painted)
                .then(|| (ScrubPaintOwner::Settling, painting.requested_at.elapsed())),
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
                if let Err(error) = self.advance_scrub() {
                    self.last_message = Some(error.to_string());
                }
            }
            ScrubPaintOwner::Settling => {
                let resume_playback = matches!(
                    self.scrub,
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
                    if let Err(error) = self.queue(ReplayOperation::SetPlayback { playing: true }) {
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

    fn queue_scrub_seek(&mut self) -> Result<Option<ReplayRequestId>, ReplayControllerError> {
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
        let request_id = self.queue(ReplayOperation::Seek {
            sensor_time_us: target_us,
            reset_temporal_state: true,
        })?;
        let painted_after_sequence = self.last_painted_preview_sequence.unwrap_or(0);
        if let Some(session) = self.scrub.session_mut() {
            session.pending = Some(ScrubSeekWait {
                request_id,
                target_us,
                painted_after_sequence,
                result_accepted: false,
                target_frame_painted: false,
                requested_at: Instant::now(),
            });
        }
        Ok(Some(request_id))
    }

    fn advance_scrub(&mut self) -> Result<Option<ReplayRequestId>, ReplayControllerError> {
        enum ScrubNext {
            Hold,
            QueueSeek,
            ResumePlayback,
            Finish,
            Settle(ScrubSeekWait, bool),
        }

        if let Some(request) = self.request.request() {
            return Ok(Some(request.request_id));
        }
        let timeline = self
            .snapshot()
            .ok_or(ReplayControllerError::NoTimeline)?
            .timeline
            .clone();
        let mut state = std::mem::replace(&mut self.scrub, ScrubState::Idle);
        let next = match &mut state {
            ScrubState::Idle | ScrubState::Resuming => ScrubNext::Hold,
            ScrubState::Dragging(session) => {
                if session
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.result_accepted)
                {
                    session.painting = session.pending.take();
                }
                if session.target_us != timeline.cursor_us && session.pending.is_none() {
                    ScrubNext::QueueSeek
                } else {
                    ScrubNext::Hold
                }
            }
            ScrubState::Released(session) => {
                if session
                    .pending
                    .as_ref()
                    .is_some_and(|pending| !pending.result_accepted)
                {
                    ScrubNext::Hold
                } else {
                    if session
                        .pending
                        .as_ref()
                        .is_some_and(|pending| pending.result_accepted)
                    {
                        session.painting = session.pending.take();
                    }
                    if session.target_us != timeline.cursor_us {
                        ScrubNext::QueueSeek
                    } else if let Some(painting) = session.painting.take() {
                        ScrubNext::Settle(painting, session.resume_playback)
                    } else if session.resume_playback && !timeline.playing {
                        ScrubNext::ResumePlayback
                    } else {
                        ScrubNext::Finish
                    }
                }
            }
            ScrubState::Settling {
                painting,
                resume_playback,
            } => {
                if painting.result_accepted && painting.target_frame_painted {
                    if *resume_playback && !timeline.playing {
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
            ScrubNext::QueueSeek => self.queue_scrub_seek(),
            ScrubNext::ResumePlayback => self
                .queue(ReplayOperation::SetPlayback { playing: true })
                .map(Some),
            ScrubNext::Hold | ScrubNext::Finish | ScrubNext::Settle(_, _) => Ok(None),
        }
    }

    fn reconcile_scrub_result(
        &mut self,
        request_id: ReplayRequestId,
        operation: &ReplayOperation,
        _preview_sequence: Option<u64>,
    ) {
        match operation {
            ReplayOperation::SetPlayback { playing: false } => {
                if self
                    .snapshot()
                    .is_some_and(|snapshot| !snapshot.timeline.playing)
                {
                    if let Err(error) = self.advance_scrub() {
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
                if pending.request_id != request_id || pending.target_us != *sensor_time_us {
                    return;
                }
                if accepted {
                    if let Some(session) = self.scrub.session_mut()
                        && let Some(mut pending) = session.pending.take()
                    {
                        pending.result_accepted = true;
                        session.painting = Some(pending);
                    }
                    if !self.acknowledge_scrub_paint()
                        && let Err(error) = self.advance_scrub()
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
                        let _ = self.queue(ReplayOperation::SetPlayback { playing: true });
                        self.last_message = last_message;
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
        self.ensure_action_available()?;
        let timeline = &self
            .snapshot()
            .ok_or(ReplayControllerError::NoTimeline)?
            .timeline;
        if !timeline.sensor_time_range.contains(sensor_time_us) {
            return Err(ReplayControllerError::InvalidRange(
                "Choose a position inside the recording.".into(),
            ));
        }
        self.scrub = ScrubState::Idle;
        let request_id = self.queue(ReplayOperation::Seek {
            sensor_time_us,
            reset_temporal_state: true,
        })?;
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

    pub fn request_playback(
        &mut self,
        playing: bool,
    ) -> Result<ReplayRequestId, ReplayControllerError> {
        self.ensure_action_available()?;
        self.queue(ReplayOperation::SetPlayback { playing })
    }

    pub fn request_toggle_playback(&mut self) -> Result<ReplayRequestId, ReplayControllerError> {
        let intent = self
            .playback_intent()
            .ok_or(ReplayControllerError::NoTimeline)?;
        self.request_playback(intent.requests_playback())
    }

    pub fn request_source_relocation(
        &mut self,
        path: PathBuf,
    ) -> Result<Option<ReplayRequestId>, ReplayControllerError> {
        self.ensure_source_context()?;
        if self.connected.is_none() {
            return Err(ReplayControllerError::TransportUnavailable);
        }
        if self.request.is_blocking() {
            self.pending_relocation = Some(path);
            return Ok(None);
        }
        self.queue(ReplayOperation::RelocateSource { path })
            .map(Some)
    }

    fn flush_pending_relocation(&mut self) {
        let Some(path) = self.pending_relocation.clone() else {
            return;
        };
        if self.connected.is_none() || self.request.is_blocking() {
            return;
        }
        if self.queue(ReplayOperation::RelocateSource { path }).is_ok() {
            self.pending_relocation = None;
        }
    }

    pub fn request_rate(&mut self, rate: f64) -> Result<ReplayRequestId, ReplayControllerError> {
        self.ensure_action_available()?;
        validate_playback_rate(rate).map_err(ReplayControllerError::InvalidParameters)?;
        self.queue(ReplayOperation::SetRate { rate })
    }

    pub fn request_step_backward(&mut self) -> Result<ReplayRequestId, ReplayControllerError> {
        self.request_step(false)
    }

    pub fn request_step_forward(&mut self) -> Result<ReplayRequestId, ReplayControllerError> {
        self.request_step(true)
    }

    fn request_step(&mut self, forward: bool) -> Result<ReplayRequestId, ReplayControllerError> {
        self.ensure_action_available()?;
        let timeline = &self
            .snapshot()
            .ok_or(ReplayControllerError::NoTimeline)?
            .timeline;
        let target = if forward {
            timeline.next_step_target_us
        } else {
            timeline.previous_step_target_us
        };
        if timeline.playing {
            let request_id = self.queue(ReplayOperation::SetPlayback { playing: false })?;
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
                "No later event to step to.".into()
            } else {
                "No earlier event to step to.".into()
            })
        })?;
        let current = timeline.cursor_us;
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
        let request_id = self.queue(operation)?;
        self.seek_settle_target_us = Some(target);
        Ok(request_id)
    }

    pub fn request_set_in_point(&mut self) -> Result<ReplayRequestId, ReplayControllerError> {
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
                "The in point must come before the out point.".into(),
            ));
        }
        self.queue(ReplayOperation::SetInPoint {
            sensor_time_us: timeline.cursor_us,
        })
    }

    pub fn request_set_out_point(&mut self) -> Result<ReplayRequestId, ReplayControllerError> {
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
                "The out point must come after the in point and the start of the recording.".into(),
            ));
        }
        self.queue(ReplayOperation::SetOutPoint {
            end_us_exclusive: u128::from(timeline.cursor_us),
        })
    }

    pub fn request_set_playback_loop(
        &mut self,
        enabled: bool,
    ) -> Result<Option<ReplayRequestId>, ReplayControllerError> {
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
        self.queue(ReplayOperation::SetPlaybackLoop { enabled })
            .map(Some)
    }

    fn flush_pending_playback_loop(&mut self) {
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
        if self
            .queue(ReplayOperation::SetPlaybackLoop { enabled })
            .is_ok()
        {
            self.pending_playback_loop = None;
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
                "Choose a range inside the recording.".into(),
            ));
        }
        Ok(())
    }

    pub fn request_set_range(
        &mut self,
        range: SensorTimeRange,
    ) -> Result<ReplayRequestId, ReplayControllerError> {
        self.ensure_action_available()?;
        self.validate_range_selection(range)?;
        self.queue(ReplayOperation::SetRange { range })
    }

    pub fn request_select_range(
        &mut self,
        range: SensorTimeRange,
    ) -> Result<ReplayRequestId, ReplayControllerError> {
        self.ensure_action_available()?;
        self.validate_range_selection(range)?;
        self.queue(ReplayOperation::SelectRange { range })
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
        let snapshot = self.snapshot().ok_or(ReplayControllerError::NoTimeline)?;
        let mut filters = self
            .draft_filters
            .clone()
            .ok_or(ReplayControllerError::NoTimeline)?;
        if filters.filters.iter().any(|filter| filter.kind() == kind) {
            return Err(ReplayControllerError::InvalidParameters(format!(
                "{} is already in the filter chain.",
                kind.label()
            )));
        }
        let time = snapshot.timeline.sensor_time_range;
        let geometry = snapshot.timeline.geometry;
        let filter = match kind {
            ReplayFilterKind::TemporalRange => {
                ReplayFilterSpec::TemporalRange(TemporalRangeFilter {
                    start_us: time.start_us,
                    end_us_exclusive: time.end_us_exclusive(),
                })
            }
            ReplayFilterKind::SpatialRoi => {
                let side = 64_u32.min(geometry.width).min(geometry.height).max(1);
                let x_min = (geometry.width - side) / 2;
                let y_min = (geometry.height - side) / 2;
                ReplayFilterSpec::SpatialRoi(SpatialROIFilter {
                    x_min,
                    y_min,
                    x_max_exclusive: x_min + side,
                    y_max_exclusive: y_min + side,
                })
            }
            ReplayFilterKind::Polarity => ReplayFilterSpec::Polarity(PolarityFilter {
                include_on: true,
                include_off: true,
            }),
            ReplayFilterKind::PerPixelRefractory => {
                ReplayFilterSpec::PerPixelRefractory(PerPixelRefractoryFilter { refractory_us: 1 })
            }
            ReplayFilterKind::SpatiotemporalNeighbor => {
                ReplayFilterSpec::SpatiotemporalNeighbor(SpatiotemporalNeighborFilter {
                    time_window_us: 1,
                    radius_px: 1,
                    min_neighbors: 1,
                })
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
                "The selected filter is no longer in the chain.".into(),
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
        .ok_or_else(|| {
            ReplayControllerError::InvalidParameters(
                "The filter is already at that end of the chain.".into(),
            )
        })?;
        if index >= filters.filters.len() {
            return Err(ReplayControllerError::InvalidParameters(
                "The selected filter is no longer in the chain.".into(),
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
        let Some(ReplayFilterSpec::Polarity(polarity)) = filters.filters.get_mut(index) else {
            return Err(ReplayControllerError::InvalidParameters(
                "The selected filter is not a polarity filter.".into(),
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
        self.ensure_action_available()?;
        let snapshot = self.snapshot().ok_or(ReplayControllerError::NoTimeline)?;
        let filters = self
            .draft_filters
            .clone()
            .ok_or(ReplayControllerError::NoTimeline)?;
        filters.validate(
            snapshot.timeline.sensor_time_range.as_exclusive_range(),
            snapshot.timeline.geometry,
        )?;
        if filters == snapshot.filters {
            return Err(ReplayControllerError::NoChanges);
        }
        self.queue(ReplayOperation::SetFilters {
            filters,
            preserve_original_events: true,
            reset_temporal_state: true,
        })
    }

    pub fn request_reset_filters(&mut self) -> Result<ReplayRequestId, ReplayControllerError> {
        self.ensure_action_available()?;
        self.queue(ReplayOperation::ResetFilters {
            preserve_original_events: true,
            reset_temporal_state: true,
        })
    }

    pub fn request_set_bypass(
        &mut self,
        bypassed: bool,
    ) -> Result<ReplayRequestId, ReplayControllerError> {
        self.ensure_action_available()?;
        self.queue(ReplayOperation::SetBypass {
            bypassed,
            preserve_original_events: true,
            reset_temporal_state: true,
        })
    }

    pub fn request_export_clip(
        &mut self,
        mode: ClipExportMode,
    ) -> Result<ReplayRequestId, ReplayControllerError> {
        self.ensure_action_available()?;
        let (generation, snapshot) = self
            .connected
            .as_ref()
            .ok_or(ReplayControllerError::NoTimeline)?;
        let range = snapshot
            .timeline
            .selection()?
            .ok_or(ReplayControllerError::NoSelection)?;
        if self.host.export_directory.as_os_str().is_empty() {
            return Err(ReplayControllerError::InvalidParameters(
                "Choose an export folder in Settings.".into(),
            ));
        }
        if mode == ClipExportMode::FilteredDerived && snapshot.filters.filters.is_empty() {
            return Err(ReplayControllerError::InvalidParameters(
                "Filtered derived export needs at least one applied filter.".into(),
            ));
        }
        if mode == ClipExportMode::FilteredDerived && self.filters_dirty() {
            return Err(ReplayControllerError::InvalidParameters(
                "Apply the filter draft before exporting a filtered derived clip.".into(),
            ));
        }
        let request_id = ReplayRequestId(
            self.next_request_id
                .checked_add(1)
                .ok_or(ReplayControllerError::RequestSequenceExhausted)?,
        );
        let filter_specs = if mode == ClipExportMode::FilteredDerived {
            snapshot.filters.clone()
        } else {
            ReplayFilterChain::empty()
        };
        let output_path = clip_output_path(
            &snapshot.timeline.source_path,
            &self.host.export_directory,
            range,
            mode,
            *generation,
            request_id,
        );
        self.queue(ReplayOperation::ExportClip {
            range,
            mode,
            filter_specs,
            output_path,
            source_generation: *generation,
        })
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
        let range = snapshot.timeline.selection().ok().flatten()?;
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
        self.take_requests_at(Instant::now())
    }

    pub fn take_requests_at(&mut self, now: Instant) -> Vec<ReplayAnalysisRequest> {
        self.request.take_requests(now)
    }

    pub fn take_export_cancel_requests(&mut self) -> Vec<ReplayExportCancelRequest> {
        self.take_export_cancel_requests_at(Instant::now())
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
        self.mark_dispatched_at(generation, request_id, Instant::now())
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
        self.reconcile_scrub_result(request_id, &operation, None);
        self.flush_pending_playback_loop();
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
            .extend_for_progress(event.generation, event.request_id, Instant::now());
        self.export_progress = Some(event.progress);
        let Some(progress) = self.export_progress.as_ref() else {
            return false;
        };
        self.last_message = Some(format!(
            "Clip export · input {} events, {} triggers · selected {} events, {} triggers · {} decoded bytes, {} output bytes.",
            progress.input_events,
            progress.input_triggers,
            progress.selected_events,
            progress.selected_triggers,
            progress.decoded_sensor_bytes,
            progress.output_payload_bytes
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
                    self.reconcile_applied(&pending.operation, snapshot, temporal_state_reset);
            }
        }
        self.reconcile_scrub_result(request_id, &operation, preview_sequence);
        if let Some(direction) = step_after_pause
            && snapshot_applied
            && matches!(operation, ReplayOperation::SetPlayback { playing: false })
            && self
                .snapshot()
                .is_some_and(|snapshot| !snapshot.timeline.playing)
            && let Err(error) = self.request_step(direction == StepDirection::Forward)
        {
            self.last_message = Some(error.to_string());
        }
        self.flush_pending_relocation();
        self.flush_pending_playback_loop();
        true
    }

    fn reconcile_export(&mut self, request: &ReplayAnalysisRequest, receipt: ClipExportReceipt) {
        let (range, mode, filter_specs, output_path) = match &request.operation {
            ReplayOperation::ExportClip {
                range,
                mode,
                filter_specs,
                output_path,
                ..
            } => (*range, *mode, filter_specs, output_path),
            _ => {
                self.last_message = Some(
                    "The export result does not match the request. No export is marked successful."
                        .into(),
                );
                return;
            }
        };
        if receipt.clip_type != mode
            || receipt.start_sensor_time_us != range.start_us
            || receipt.end_sensor_time_us_exclusive != range.end_us_exclusive
            || receipt.input_identity.path != request.input_path
            || receipt.output_path != *output_path
            || receipt.output_path == receipt.input_identity.path
            || receipt.output_path.parent() != Some(self.host.export_directory.as_path())
            || (mode == ClipExportMode::OriginalEvents
                && receipt.applied_filters_json.trim() != "[]")
            || (mode == ClipExportMode::FilteredDerived
                && (filter_specs.filters.is_empty()
                    || receipt.applied_filters_json.trim().is_empty()
                    || receipt.applied_filters_json.trim() == "[]"))
        {
            self.last_message = Some(
                "The export result does not match the selected clip. No export is marked successful."
                    .into(),
            );
            return;
        }
        self.last_message = Some(format!(
            "Exported {} [{}, {}) µs · {} events · {} triggers · {} bytes · {}.",
            mode.label(),
            range.start_us,
            range.end_us_exclusive,
            receipt.events_written,
            receipt.triggers_written,
            receipt.output_file_bytes,
            receipt.output_path.display()
        ));
    }

    fn reconcile_applied(
        &mut self,
        operation: &ReplayOperation,
        snapshot: ReplayAnalysisSnapshot,
        temporal_state_reset: bool,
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
        self.connected = Some((*generation, snapshot));
        self.painted_cursor_us = None;
        if !matches!(
            operation,
            ReplayOperation::Seek { .. }
                | ReplayOperation::StepBackward { .. }
                | ReplayOperation::StepForward { .. }
        ) {
            self.seek_settle_target_us = None;
        }
        self.reset_playback_cursor_at(Instant::now());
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

    fn queue(
        &mut self,
        operation: ReplayOperation,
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
        let is_export = matches!(&operation, ReplayOperation::ExportClip { .. });
        let request = ReplayAnalysisRequest {
            generation: *generation,
            request_id,
            input_path,
            operation,
        };
        self.request.queue(request, Instant::now());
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
        self.flush_pending_relocation();
        self.flush_pending_playback_loop();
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

impl ReplayOperation {
    fn matches(&self, snapshot: &ReplayAnalysisSnapshot) -> bool {
        match self {
            Self::SetPlayback { playing } => snapshot.timeline.playing == *playing,
            Self::SetRate { rate } => snapshot.timeline.rate == *rate,
            Self::Seek { sensor_time_us, .. }
            | Self::StepBackward {
                to_sensor_time_us: sensor_time_us,
                ..
            }
            | Self::StepForward {
                to_sensor_time_us: sensor_time_us,
                ..
            } => snapshot.timeline.cursor_us == *sensor_time_us,
            Self::SetInPoint { sensor_time_us } => {
                snapshot.timeline.in_point_us() == Some(*sensor_time_us)
            }
            Self::SetOutPoint { end_us_exclusive } => {
                snapshot.timeline.out_point_us_exclusive() == Some(*end_us_exclusive)
            }
            Self::SetRange { range } | Self::SelectRange { range } => {
                snapshot.timeline.in_point_us() == Some(range.start_us)
                    && snapshot.timeline.out_point_us_exclusive() == Some(range.end_us_exclusive)
            }
            Self::SetPlaybackLoop { enabled } => snapshot.timeline.playback_loop == *enabled,
            Self::SetFilters { filters, .. } => snapshot.filters == *filters,
            Self::SetBypass { bypassed, .. } => snapshot.filters_bypassed == *bypassed,
            Self::ResetFilters { .. } => snapshot.filters == ReplayFilterChain::empty(),
            Self::ExportClip { .. } => false,
            Self::RelocateSource { path } => snapshot.timeline.source_path == *path,
        }
    }

    fn requires_temporal_reset(&self) -> bool {
        match self {
            Self::Seek {
                reset_temporal_state,
                ..
            }
            | Self::StepBackward {
                reset_temporal_state,
                ..
            }
            | Self::StepForward {
                reset_temporal_state,
                ..
            }
            | Self::SetFilters {
                reset_temporal_state,
                ..
            }
            | Self::SetBypass {
                reset_temporal_state,
                ..
            }
            | Self::ResetFilters {
                reset_temporal_state,
                ..
            } => *reset_temporal_state,
            Self::SelectRange { .. } => true,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterParameter {
    TemporalStart,
    TemporalEnd,
    RoiXMin,
    RoiYMin,
    RoiXMaxExclusive,
    RoiYMaxExclusive,
    RefractoryUs,
    NeighborWindowUs,
    NeighborRadiusPx,
    NeighborMinimum,
}

impl FilterParameter {
    const COUNT: usize = 10;

    fn index(self) -> usize {
        match self {
            Self::TemporalStart => 0,
            Self::TemporalEnd => 1,
            Self::RoiXMin => 2,
            Self::RoiYMin => 3,
            Self::RoiXMaxExclusive => 4,
            Self::RoiYMaxExclusive => 5,
            Self::RefractoryUs => 6,
            Self::NeighborWindowUs => 7,
            Self::NeighborRadiusPx => 8,
            Self::NeighborMinimum => 9,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::TemporalStart => "start-us",
            Self::TemporalEnd => "end-us-exclusive",
            Self::RoiXMin => "x-min",
            Self::RoiYMin => "y-min",
            Self::RoiXMaxExclusive => "x-max-exclusive",
            Self::RoiYMaxExclusive => "y-max-exclusive",
            Self::RefractoryUs => "refractory-us",
            Self::NeighborWindowUs => "time-window-us",
            Self::NeighborRadiusPx => "radius-px",
            Self::NeighborMinimum => "min-neighbors",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::TemporalStart => "Start · sensor µs",
            Self::TemporalEnd => "End exclusive · sensor µs",
            Self::RoiXMin => "X minimum · px",
            Self::RoiYMin => "Y minimum · px",
            Self::RoiXMaxExclusive => "X maximum exclusive · px",
            Self::RoiYMaxExclusive => "Y maximum exclusive · px",
            Self::RefractoryUs => "Per-pixel refractory · µs",
            Self::NeighborWindowUs => "Neighbor time window · µs",
            Self::NeighborRadiusPx => "Neighbor radius · px (1–4)",
            Self::NeighborMinimum => "Minimum neighbors · count",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayFilterField {
    pub index: usize,
    pub parameter: FilterParameter,
}

impl ReplayFilterField {
    fn value(self, chain: &ReplayFilterChain) -> Option<String> {
        let filter = chain.filters.get(self.index)?;
        Some(match (filter, self.parameter) {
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
            (
                ReplayFilterSpec::SpatiotemporalNeighbor(filter),
                FilterParameter::NeighborWindowUs,
            ) => filter.time_window_us.to_string(),
            (
                ReplayFilterSpec::SpatiotemporalNeighbor(filter),
                FilterParameter::NeighborRadiusPx,
            ) => filter.radius_px.to_string(),
            (
                ReplayFilterSpec::SpatiotemporalNeighbor(filter),
                FilterParameter::NeighborMinimum,
            ) => filter.min_neighbors.to_string(),
            _ => return None,
        })
    }

    fn update(
        self,
        chain: &mut ReplayFilterChain,
        value: &str,
    ) -> Result<(), ReplayControllerError> {
        let filter = chain.filters.get_mut(self.index).ok_or_else(|| {
            ReplayControllerError::InvalidParameters(
                "The selected filter is no longer in the chain.".into(),
            )
        })?;
        let invalid = |expected: &str| {
            ReplayControllerError::InvalidParameters(format!(
                "{} must be {expected}.",
                self.parameter.label()
            ))
        };
        match (filter, self.parameter) {
            (ReplayFilterSpec::TemporalRange(filter), FilterParameter::TemporalStart) => {
                filter.start_us = value
                    .parse()
                    .map_err(|_| invalid("an unsigned 64-bit integer"))?;
            }
            (ReplayFilterSpec::TemporalRange(filter), FilterParameter::TemporalEnd) => {
                filter.end_us_exclusive = value
                    .parse()
                    .map_err(|_| invalid("an integer from 1 through 2^64"))?;
            }
            (ReplayFilterSpec::SpatialRoi(filter), FilterParameter::RoiXMin) => {
                filter.x_min = value
                    .parse()
                    .map_err(|_| invalid("an integer from 0 through 65536"))?;
            }
            (ReplayFilterSpec::SpatialRoi(filter), FilterParameter::RoiYMin) => {
                filter.y_min = value
                    .parse()
                    .map_err(|_| invalid("an integer from 0 through 65536"))?;
            }
            (ReplayFilterSpec::SpatialRoi(filter), FilterParameter::RoiXMaxExclusive) => {
                filter.x_max_exclusive = value
                    .parse()
                    .map_err(|_| invalid("an integer from 0 through 65536"))?;
            }
            (ReplayFilterSpec::SpatialRoi(filter), FilterParameter::RoiYMaxExclusive) => {
                filter.y_max_exclusive = value
                    .parse()
                    .map_err(|_| invalid("an integer from 0 through 65536"))?;
            }
            (ReplayFilterSpec::PerPixelRefractory(filter), FilterParameter::RefractoryUs) => {
                filter.refractory_us = value
                    .parse()
                    .map_err(|_| invalid("an unsigned 64-bit integer"))?;
            }
            (
                ReplayFilterSpec::SpatiotemporalNeighbor(filter),
                FilterParameter::NeighborWindowUs,
            ) => {
                filter.time_window_us = value
                    .parse()
                    .map_err(|_| invalid("an unsigned 64-bit integer"))?;
            }
            (
                ReplayFilterSpec::SpatiotemporalNeighbor(filter),
                FilterParameter::NeighborRadiusPx,
            ) => {
                filter.radius_px = value
                    .parse()
                    .map_err(|_| invalid("an integer from 1 through 4"))?;
            }
            (
                ReplayFilterSpec::SpatiotemporalNeighbor(filter),
                FilterParameter::NeighborMinimum,
            ) => {
                filter.min_neighbors = value
                    .parse()
                    .map_err(|_| invalid("an unsigned 16-bit integer"))?;
            }
            _ => {
                return Err(ReplayControllerError::InvalidParameters(
                    "The field does not belong to the selected filter.".into(),
                ));
            }
        }
        Ok(())
    }
}

impl ReplayFilterChain {
    fn validate_identity(&self) -> Result<(), ReplayControllerError> {
        if self.filters.len() > MAX_FILTER_COUNT {
            return Err(ReplayControllerError::InvalidParameters(format!(
                "At most {MAX_FILTER_COUNT} distinct filters are supported."
            )));
        }
        let mut seen = [false; MAX_FILTER_COUNT];
        for filter in &self.filters {
            let kind = filter.kind();
            let index = kind.index();
            if seen[index] {
                return Err(ReplayControllerError::InvalidParameters(format!(
                    "{} may appear only once in the ordered filter chain.",
                    kind.label()
                )));
            }
            seen[index] = true;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ReplayTimeUnit {
    #[default]
    Clock,
    Seconds,
    Milliseconds,
    Microseconds,
}

impl ReplayTimeUnit {
    const ALL: [Self; 4] = [
        Self::Clock,
        Self::Seconds,
        Self::Milliseconds,
        Self::Microseconds,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Clock => "Clock",
            Self::Seconds => "s",
            Self::Milliseconds => "ms",
            Self::Microseconds => "µs",
        }
    }

    fn element_id(self) -> &'static str {
        match self {
            Self::Clock => "replay-time-unit-clock",
            Self::Seconds => "replay-time-unit-seconds",
            Self::Milliseconds => "replay-time-unit-milliseconds",
            Self::Microseconds => "replay-time-unit-microseconds",
        }
    }

    fn accessible_label(self) -> &'static str {
        match self {
            Self::Clock => "Clock: display time as a clock",
            Self::Seconds => "s: display time in seconds",
            Self::Milliseconds => "ms: display time in milliseconds",
            Self::Microseconds => "µs: display time in microseconds",
        }
    }

    fn format(self, elapsed_us: u128) -> String {
        match self {
            Self::Clock => format_relative_time(elapsed_us),
            Self::Seconds => format!("{}.{:06} s", elapsed_us / 1_000_000, elapsed_us % 1_000_000),
            Self::Milliseconds => format!("{}.{:03} ms", elapsed_us / 1_000, elapsed_us % 1_000),
            Self::Microseconds => format!("{elapsed_us} µs"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanelAction {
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

enum PanelActivation {
    Request(Result<ReplayRequestId, ReplayControllerError>),
    Draft(Result<(), ReplayControllerError>),
    Cancel(Result<(), ReplayControllerError>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DisabledFilter {
    spec: ReplayFilterSpec,
    position: usize,
}

struct TimeEditSession {
    input: Entity<ContextTextInput>,
    error: Option<String>,
    _subscription: Subscription,
}

struct RequestDeadline {
    at: Instant,
    _task: gpui::Task<()>,
}

pub struct ReplayAnalysisPanel {
    controller: ReplayAnalysisController,
    supervisor: Option<crate::process_supervisor::Supervisor>,
    track_geometry: Rc<Cell<TimelineTrackGeometry>>,
    track_bounds: Rc<Cell<Option<[f32; 4]>>>,
    focus_handle: FocusHandle,
    time_display_focus: FocusHandle,
    export_mode: ClipExportMode,
    time_unit: ReplayTimeUnit,
    time_unit_focus: [FocusHandle; 4],
    time_unit_menu_open: bool,
    time_edit: Option<TimeEditSession>,
    scroll_seek: ScrollSeekCoalescer,
    native_source_path: Option<PathBuf>,
    native_event_job: native_event_job::NativeEventJobManager,
    native_event_job_snapshot: native_event_job::NativeEventJobSnapshot,
    native_event_job_task: Option<gpui::Task<()>>,
    rerun_link: crate::rerun_link::PlaybackLink,
    _rerun_link_task: gpui::Task<()>,
    editing_filter: Option<ReplayFilterField>,
    edit_buffer: String,
    edit_pristine: bool,
    skip_next_keyboard_event: bool,
    selected_filter: Option<usize>,
    disabled_filters: Vec<DisabledFilter>,
    filter_scroll: ScrollHandle,
    filter_row_focus: [FocusHandle; MAX_FILTER_COUNT],
    filter_field_focus: [FocusHandle; FilterParameter::COUNT],
    edit_focus: FocusHandle,
    secondary_tools_open: bool,
    filter_drawer_open: bool,
    filter_drawer_explicit: bool,
    filter_choices_open: bool,
    speed_menu_open: bool,
    rerun_details_open: bool,
    cursor_animation_frame_scheduled: bool,
    request_deadline: Option<RequestDeadline>,
    playback_shortcuts: PlaybackShortcuts,
    range_drag: Option<RangeDrag>,
    message: Option<String>,
    developer_mode: bool,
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
                if this.update(cx, |_, cx| cx.notify()).is_err() {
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
            time_unit_menu_open: false,
            time_edit: None,
            scroll_seek: ScrollSeekCoalescer::default(),
            native_source_path: None,
            native_event_job: native_event_job::NativeEventJobManager::with_rerun_viewer(
                rerun_application,
            ),
            native_event_job_snapshot: native_event_job::NativeEventJobSnapshot::default(),
            native_event_job_task: None,
            rerun_link,
            _rerun_link_task: rerun_link_task,
            editing_filter: None,
            edit_buffer: String::new(),
            edit_pristine: false,
            skip_next_keyboard_event: false,
            selected_filter: None,
            disabled_filters: Vec::new(),
            filter_scroll: ScrollHandle::new(),
            filter_row_focus: std::array::from_fn(|_| cx.focus_handle()),
            filter_field_focus: std::array::from_fn(|_| cx.focus_handle()),
            edit_focus: cx.focus_handle(),
            secondary_tools_open: false,
            filter_drawer_open: false,
            filter_drawer_explicit: false,
            filter_choices_open: false,
            speed_menu_open: false,
            rerun_details_open: false,
            cursor_animation_frame_scheduled: false,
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

    pub fn controller(&self) -> &ReplayAnalysisController {
        &self.controller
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
        self.time_edit.is_some() || self.editing_filter.is_some()
    }

    pub fn observed_track_bounds(&self) -> Option<[f32; 4]> {
        self.track_bounds.get()
    }

    fn schedule_cursor_animation(
        &mut self,
        animating: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if !animating || self.cursor_animation_frame_scheduled {
            return;
        }
        self.cursor_animation_frame_scheduled = true;
        let panel = cx.weak_entity();
        window.on_next_frame(move |_, cx| {
            let _ = panel.update(cx, |panel, cx| {
                panel.cursor_animation_frame_scheduled = false;
                cx.notify();
            });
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
            if self.native_event_job.snapshot().status.is_active() {
                let _ = self.native_event_job.cancel();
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
        let canonical = std::fs::canonicalize(&path).unwrap_or(path);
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
            let _ = this.update(cx, |panel, cx| {
                panel.expire_request_at(Instant::now(), cx);
                panel.arm_request_deadline(cx);
            });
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
            if (host.source != Source::Replay || !host.replay_session_active)
                && self.native_event_job.snapshot().status.is_active()
            {
                let _ = self.native_event_job.cancel();
            }
            self.controller.set_host_context(host);
            self.editing_filter = None;
            self.edit_buffer.clear();
            self.edit_pristine = false;
            self.skip_next_keyboard_event = false;
            self.selected_filter = None;
            self.disabled_filters.clear();
            self.secondary_tools_open = false;
            self.filter_drawer_open = false;
            self.filter_drawer_explicit = false;
            self.filter_choices_open = false;
            self.speed_menu_open = false;
            self.time_unit_menu_open = false;
            self.time_edit = None;
            self.scroll_seek.clear();
            self.message = None;
            cx.notify();
        }
    }

    fn native_export_enabled(&self) -> bool {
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
    fn native_job_enabled(&self) -> bool {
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

    fn rerun_unavailable_reason(&self) -> Option<String> {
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
    fn rerun_unavailable_short_reason(&self) -> Option<&'static str> {
        self.rerun_unavailable_reason()
            .as_deref()
            .map(rerun_short_reason)
    }

    fn rerun_link_unavailable_reason(&self) -> Option<&'static str> {
        if self.native_event_job_snapshot.viewer_endpoint.is_none() {
            return Some("Link Playback needs an open Rerun viewer.");
        }
        if self.controller.snapshot().is_none() {
            return Some("Link Playback needs a replay timeline.");
        }
        None
    }

    fn rerun_hint_text_for(&self, rerun_available: bool) -> Option<String> {
        if !rerun_available {
            return None;
        }
        let has_selection = self
            .controller
            .snapshot()
            .and_then(|snapshot| snapshot.timeline.selection().ok().flatten())
            .is_some();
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
    fn rerun_hint_text(&self) -> Option<String> {
        self.rerun_hint_text_for(self.rerun_unavailable_reason().is_none())
    }

    fn selected_filter_index(&self) -> Option<usize> {
        let count = self.controller.draft_filters()?.filters.len();
        self.selected_filter.filter(|index| *index < count)
    }

    fn select_filter(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        self.selected_filter = Some(index);
        self.editing_filter = None;
        self.edit_buffer.clear();
        self.edit_pristine = false;
        self.filter_scroll.scroll_to_item(index);
        self.message = Some("Edit its parameters, then apply the draft.".into());
        cx.notify();
    }

    fn close_filter_editor(&mut self, cx: &mut Context<'_, Self>) {
        self.selected_filter = None;
        self.editing_filter = None;
        self.edit_buffer.clear();
        self.edit_pristine = false;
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
                    self.editing_filter = None;
                    self.edit_buffer.clear();
                } else if self
                    .selected_filter
                    .is_some_and(|selected| selected > index)
                {
                    self.selected_filter = self.selected_filter.map(|selected| selected - 1);
                }
                self.editing_filter = None;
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

    fn has_filter_room(&self) -> bool {
        self.controller
            .draft_filters()
            .is_some_and(|filters| filters.filters.len() < MAX_FILTER_COUNT)
    }

    fn filter_kind_available(&self, kind: ReplayFilterKind) -> bool {
        self.controller
            .draft_filters()
            .is_some_and(|filters| !filters.filters.iter().any(|filter| filter.kind() == kind))
    }

    fn rerun_status_label(&self) -> &'static str {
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
                self.native_event_job_task = Some(cx.spawn(async move |this, cx| {
                    while subscription.changed().await {
                        let snapshot = manager.snapshot();
                        let terminal = !snapshot.status.is_active();
                        if this
                            .update(cx, |panel, cx| {
                                panel.native_event_job_snapshot = snapshot;
                                cx.notify();
                            })
                            .is_err()
                        {
                            let _ = manager.cancel();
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
            self.time_edit = None;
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
            self.time_edit = None;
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
            .draft_filters
            .as_ref()
            .or_else(|| self.controller.snapshot().map(|snapshot| &snapshot.filters))?;
        chain.filters.iter().find_map(|spec| match spec {
            ReplayFilterSpec::SpatialRoi(roi) => Some(roi.clone()),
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
            && filter.x_max_exclusive >= geometry.width
            && filter.y_max_exclusive >= geometry.height
        {
            return None;
        }
        SpatialRoi::new(
            u16::try_from(filter.x_min).ok()?,
            u16::try_from(filter.y_min).ok()?,
            u16::try_from(filter.x_max_exclusive).ok()?,
            u16::try_from(filter.y_max_exclusive).ok()?,
        )
        .ok()
    }

    pub(crate) fn set_spatial_roi(&mut self, roi: SpatialROIFilter, cx: &mut Context<'_, Self>) {
        let Some(snapshot) = self.controller.snapshot().cloned() else {
            return;
        };
        let mut chain = self
            .controller
            .draft_filters
            .clone()
            .unwrap_or_else(|| snapshot.filters.clone());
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
        if let Err(error) = chain.validate(
            snapshot.timeline.sensor_time_range.as_exclusive_range(),
            snapshot.timeline.geometry,
        ) {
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

    fn activate(&mut self, action: PanelAction, cx: &mut Context<'_, Self>) {
        match action {
            PanelAction::AnalyzeNativeReplay => {
                let roi = self.active_spatial_roi();
                let kind = if let Some(range) = self
                    .controller
                    .snapshot()
                    .and_then(|snapshot| snapshot.timeline.selection().ok().flatten())
                {
                    native_event_job::NativeEventJobKind::InspectInterval {
                        start_us: range.start_us,
                        end_us_exclusive: range.end_us_exclusive,
                        roi,
                    }
                } else {
                    native_event_job::NativeEventJobKind::AnalyzeRerun { start_us: 0, roi }
                };
                self.start_native_job(kind, cx);
                return;
            }
            PanelAction::InspectSelectedReplay => {
                if let Some(range) = self
                    .controller
                    .snapshot()
                    .and_then(|snapshot| snapshot.timeline.selection().ok().flatten())
                {
                    self.start_native_job(
                        native_event_job::NativeEventJobKind::InspectInterval {
                            start_us: range.start_us,
                            end_us_exclusive: range.end_us_exclusive,
                            roi: self.active_spatial_roi(),
                        },
                        cx,
                    );
                } else {
                    self.message = Some("Select a time range first.".into());
                    cx.notify();
                }
                return;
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
                return;
            }
            PanelAction::ToggleRerunDetails => {
                self.rerun_details_open = !self.rerun_details_open;
                cx.notify();
                return;
            }
            PanelAction::ExportNativeReplay => {
                self.start_native_job(native_event_job::NativeEventJobKind::ExportArrays, cx);
                return;
            }
            PanelAction::CancelNativeJob => {
                self.cancel_native_job(cx);
                return;
            }
            PanelAction::AddFilter(kind) => {
                if let Some(disabled_index) = self
                    .disabled_filters
                    .iter()
                    .position(|disabled| disabled.spec.kind() == kind)
                {
                    self.enable_filter(disabled_index, cx);
                    return;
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
                return;
            }
            PanelAction::SelectFilter(index) => {
                self.select_filter(index, cx);
                return;
            }
            PanelAction::CloseFilterEditor => {
                self.close_filter_editor(cx);
                return;
            }
            PanelAction::DisableFilter(index) => {
                self.disable_filter(index, cx);
                return;
            }
            PanelAction::EnableFilter(disabled_index) => {
                self.enable_filter(disabled_index, cx);
                return;
            }
            PanelAction::RemoveDisabledFilter(disabled_index) => {
                self.remove_disabled_filter(disabled_index, cx);
                return;
            }
            _ => {}
        }
        let activation = match action {
            PanelAction::TogglePlayback => {
                PanelActivation::Request(self.controller.request_toggle_playback())
            }
            PanelAction::SelectRate(rate) => {
                self.speed_menu_open = false;
                PanelActivation::Request(self.controller.request_rate(rate.value()))
            }
            PanelAction::ToggleSpeedMenu => {
                self.speed_menu_open = !self.speed_menu_open;
                cx.notify();
                return;
            }
            PanelAction::StepBackward => {
                PanelActivation::Request(self.controller.request_step_backward())
            }
            PanelAction::StepForward => {
                PanelActivation::Request(self.controller.request_step_forward())
            }
            PanelAction::SetInPoint => {
                PanelActivation::Request(self.controller.request_set_in_point())
            }
            PanelAction::SetOutPoint => {
                PanelActivation::Request(self.controller.request_set_out_point())
            }
            PanelAction::ClearRange => {
                let _ = self.controller.request_set_playback_loop(false);
                let range = self
                    .controller
                    .snapshot()
                    .map(|snapshot| snapshot.timeline.sensor_time_range.as_exclusive_range());
                PanelActivation::Request(
                    range.map_or(Err(ReplayControllerError::NoTimeline), |range| {
                        self.controller.request_set_range(range)
                    }),
                )
            }
            PanelAction::AddFilter(kind) => {
                PanelActivation::Draft(self.controller.add_filter(kind))
            }
            PanelAction::RemoveFilter(index) => {
                let result = self.controller.remove_filter(index);
                if result.is_ok() {
                    self.editing_filter = None;
                    self.edit_buffer.clear();
                    self.selected_filter = match self.selected_filter {
                        Some(selected) if selected == index => None,
                        Some(selected) if selected > index => Some(selected - 1),
                        other => other,
                    };
                }
                PanelActivation::Draft(result)
            }
            PanelAction::MoveFilterUp(index) => {
                let result = self.controller.move_filter(index, true);
                if result.is_ok() {
                    self.editing_filter = None;
                    self.edit_buffer.clear();
                    if self.selected_filter == Some(index) {
                        self.selected_filter = Some(index.saturating_sub(1));
                    } else if self.selected_filter == Some(index.saturating_sub(1)) {
                        self.selected_filter = Some(index);
                    }
                }
                PanelActivation::Draft(result)
            }
            PanelAction::MoveFilterDown(index) => {
                let result = self.controller.move_filter(index, false);
                if result.is_ok() {
                    self.editing_filter = None;
                    self.edit_buffer.clear();
                    if self.selected_filter == Some(index) {
                        self.selected_filter = Some(index + 1);
                    } else if self.selected_filter == Some(index + 1) {
                        self.selected_filter = Some(index);
                    }
                }
                PanelActivation::Draft(result)
            }
            PanelAction::TogglePolarityOn(index) => {
                PanelActivation::Draft(self.controller.toggle_polarity(index, true))
            }
            PanelAction::TogglePolarityOff(index) => {
                PanelActivation::Draft(self.controller.toggle_polarity(index, false))
            }
            PanelAction::ApplyFilters => {
                PanelActivation::Request(self.controller.request_apply_filters())
            }

            PanelAction::ResetFilters => {
                self.selected_filter = None;
                self.editing_filter = None;
                self.edit_buffer.clear();
                PanelActivation::Request(self.controller.request_reset_filters())
            }
            PanelAction::ToggleBypass => {
                let bypassed = self
                    .controller
                    .snapshot()
                    .map(|snapshot| snapshot.filters_bypassed);
                PanelActivation::Request(
                    bypassed.map_or(Err(ReplayControllerError::NoTimeline), |bypassed| {
                        self.controller.request_set_bypass(!bypassed)
                    }),
                )
            }
            PanelAction::ToggleSecondaryTools => {
                self.secondary_tools_open = !self.secondary_tools_open;
                cx.notify();
                return;
            }
            PanelAction::ToggleFilterDrawer => {
                self.filter_drawer_explicit = true;
                self.filter_drawer_open = !self.filter_drawer_open;
                cx.notify();
                return;
            }
            PanelAction::ToggleFilterChoices => {
                self.filter_choices_open = !self.filter_choices_open;
                cx.notify();
                return;
            }
            PanelAction::SelectTimeUnit(unit) => {
                self.time_unit = unit;
                self.time_unit_menu_open = false;
                cx.notify();
                return;
            }
            PanelAction::ToggleTimeUnitMenu => {
                self.time_unit_menu_open = !self.time_unit_menu_open;
                cx.notify();
                return;
            }
            PanelAction::SelectExportMode(mode) => {
                self.export_mode = mode;
                self.message = Some(format!("{} selected. No export requested.", mode.label()));
                cx.notify();
                return;
            }
            PanelAction::ExportClip => {
                PanelActivation::Request(self.controller.request_export_clip(self.export_mode))
            }
            PanelAction::CancelExport => {
                PanelActivation::Cancel(self.controller.request_cancel_export())
            }
            PanelAction::AnalyzeNativeReplay
            | PanelAction::InspectSelectedReplay
            | PanelAction::ToggleRerunLink
            | PanelAction::ToggleRerunDetails
            | PanelAction::ExportNativeReplay
            | PanelAction::CancelNativeJob
            | PanelAction::SelectFilter(_)
            | PanelAction::CloseFilterEditor
            | PanelAction::DisableFilter(_)
            | PanelAction::EnableFilter(_)
            | PanelAction::RemoveDisabledFilter(_) => unreachable!(),
        };
        match activation {
            PanelActivation::Request(Ok(_)) => {
                self.message = self.controller.last_message().map(str::to_owned);
            }
            PanelActivation::Request(Err(error)) => self.message = Some(error.to_string()),
            PanelActivation::Draft(Ok(())) => {
                self.message = Some("Filter draft changed. Apply Filters to use it.".into());
            }
            PanelActivation::Draft(Err(error)) => self.message = Some(error.to_string()),
            PanelActivation::Cancel(Ok(())) => {
                self.message = self.controller.last_message().map(str::to_owned);
            }
            PanelActivation::Cancel(Err(error)) => self.message = Some(error.to_string()),
        }
        self.dispatch_with_supervisor(cx);
        cx.notify();
    }

    fn begin_filter_edit(
        &mut self,
        field: ReplayFilterField,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.controller.can_edit_filters() {
            return;
        }
        let Some(value) = self
            .controller
            .draft_filters()
            .and_then(|filters| field.value(filters))
        else {
            return;
        };
        self.edit_buffer = value;
        self.edit_pristine = true;
        self.skip_next_keyboard_event = false;
        self.editing_filter = Some(field);
        self.selected_filter = Some(field.index);
        self.filter_scroll.scroll_to_item(field.index);
        self.message = Some(format!(
            "Editing {}. Enter commits the draft; Escape cancels.",
            field.parameter.label()
        ));
        self.edit_focus.focus(window, cx);
        cx.notify();
    }

    fn begin_time_edit(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.time_edit.is_some() || !self.controller.can_interact() {
            return;
        }
        let Some(timeline) = self
            .controller
            .snapshot()
            .map(|snapshot| snapshot.timeline.clone())
        else {
            return;
        };
        let position_us = self.controller.displayed_cursor_us().map_or_else(
            || timeline.sensor_time_range.elapsed_us(timeline.cursor_us),
            |cursor_us| timeline.sensor_time_range.elapsed_us(cursor_us),
        );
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
        self.time_edit = Some(TimeEditSession {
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
                self.time_edit = None;
                self.message = self.controller.last_message().map(str::to_owned);
                self.dispatch_with_supervisor(cx);
                cx.notify();
            }
            Err(error) => self.fail_time_edit(error.to_string().as_str(), cx),
        }
    }

    fn fail_time_edit(&mut self, message: &str, cx: &mut Context<'_, Self>) {
        let Some(session) = self.time_edit.as_mut() else {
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
        if self.time_edit.take().is_some() {
            self.message = Some("Timecode edit cancelled.".into());
            cx.notify();
        }
    }

    fn filter_field_key(
        &mut self,
        field: ReplayFilterField,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.controller.can_edit_filters() {
            return;
        }
        if self.editing_filter != Some(field) {
            if event.keystroke.key.as_str() == "enter" {
                self.begin_filter_edit(field, window, cx);
            }
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" => {
                match self
                    .controller
                    .update_filter_parameter(field, &self.edit_buffer)
                {
                    Ok(()) => {
                        self.editing_filter = None;
                        self.message =
                            Some("Filter draft updated. Use Apply Filters to request it.".into());
                    }
                    Err(error) => self.message = Some(error.to_string()),
                }
                cx.notify();
            }
            "escape" => {
                self.editing_filter = None;
                self.message = Some("Filter parameter edit cancelled.".into());
                cx.notify();
            }
            "backspace" => {
                self.edit_buffer.pop();
                cx.notify();
            }
            value
                if value.len() == 1
                    && value.as_bytes()[0].is_ascii_digit()
                    && self.edit_buffer.len() < 40 =>
            {
                self.edit_buffer.push_str(value);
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

    fn scrub_by_scroll(&mut self, event: &ScrollEvent, cx: &mut Context<'_, Self>) -> bool {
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
        let Some(target_us) = scroll_scrub_target_us(event.delta.into(), width, bounds, base_us)
        else {
            return true;
        };
        self.scroll_seek.retain(target_us);
        self.advance_scroll_seek(cx);
        self.dispatch_with_supervisor(cx);
        cx.notify();
        true
    }

    fn timeline_bounds(&self) -> Option<SensorTimeBounds> {
        self.controller
            .snapshot()
            .map(|snapshot| snapshot.timeline.sensor_time_range)
    }

    fn committed_range(&self) -> Option<SensorTimeRange> {
        self.controller
            .snapshot()
            .and_then(|snapshot| snapshot.timeline.selection().ok().flatten())
    }

    fn range_position_at_x(&self, x: f32) -> Option<(u64, SensorTimeBounds, f32)> {
        let bounds = self.timeline_bounds()?;
        let fraction = self.track_geometry.get().fraction(x).ok()?;
        let sensor_time_us = bounds.sensor_time_at_fraction(fraction).ok()?;
        Some((sensor_time_us, bounds, fraction))
    }

    fn begin_range_drag(&mut self, x: f32, mode: RangeDragMode, cx: &mut Context<'_, Self>) {
        let Some((sensor_time_us, _, _)) = self.range_position_at_x(x) else {
            return;
        };
        let original = self.committed_range();
        if mode != RangeDragMode::New && original.is_none() {
            return;
        }
        self.range_drag = Some(RangeDrag {
            mode,
            anchor_us: sensor_time_us,
            current_us: sensor_time_us,
            original,
        });
        cx.notify();
    }

    fn update_range_drag(&mut self, x: f32, cx: &mut Context<'_, Self>) {
        if self.range_drag.is_none() {
            return;
        }
        let Some((sensor_time_us, _, _)) = self.range_position_at_x(x) else {
            return;
        };
        if let Some(drag) = self.range_drag.as_mut() {
            drag.current_us = sensor_time_us;
            cx.notify();
        }
    }

    fn finish_range_drag(&mut self, cx: &mut Context<'_, Self>) {
        let Some(drag) = self.range_drag.take() else {
            return;
        };
        let Some(bounds) = self.timeline_bounds() else {
            return;
        };
        let range = drag.range(bounds);
        let result = match range {
            Some(range) => self.controller.request_select_range(range).map(|_| ()),
            None => self.controller.request_seek(drag.current_us).map(|_| ()),
        };
        match result {
            Ok(()) => {
                if range.is_some() {
                    let _ = self.controller.request_set_playback_loop(true);
                }
                self.dispatch_with_supervisor(cx);
            }
            Err(error) => self.message = Some(error.to_string()),
        }
        cx.notify();
    }

    fn scrub_at_x(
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

    fn timeline_key(&mut self, event: &KeyDownEvent, cx: &mut Context<'_, Self>) {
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
            .map(|snapshot| snapshot.timeline.clone());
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
            PlaybackAction::JumpStart => match timeline.as_ref() {
                Some(timeline) => self
                    .controller
                    .request_seek(timeline.sensor_time_range.start_us)
                    .map(|_| ()),
                None => Err(ReplayControllerError::NoTimeline),
            },
            PlaybackAction::JumpEnd => match timeline.as_ref() {
                Some(timeline) => self
                    .controller
                    .request_seek(timeline.sensor_time_range.last_sensor_time_us())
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
            PlaybackAction::ClearRange => match timeline.as_ref() {
                Some(timeline) => self
                    .controller
                    .request_set_range(timeline.sensor_time_range.as_exclusive_range())
                    .map(|_| ()),
                None => Err(ReplayControllerError::NoTimeline),
            },
            PlaybackAction::SpeedDown | PlaybackAction::SpeedUp => match timeline.as_ref() {
                Some(timeline) => {
                    let up = action == PlaybackAction::SpeedUp;
                    ReplayRate::step(timeline.rate, up).map_or_else(
                        || {
                            Err(ReplayControllerError::InvalidParameters(
                                if up {
                                    "Playback speed is already at its fastest setting."
                                } else {
                                    "Playback speed is already at its slowest setting."
                                }
                                .into(),
                            ))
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

    fn gate_text(&self) -> String {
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplaySectionLayout {
    Standalone,
    Preview,
}

pub struct ReplayPanelSections {
    pub time_display: Option<gpui::AnyElement>,
    pub transport: gpui::AnyElement,
    pub selection: Option<gpui::AnyElement>,
    pub timeline: gpui::AnyElement,
    pub filters: gpui::AnyElement,
    pub export: gpui::AnyElement,
    pub rerun: gpui::AnyElement,
}

impl ReplayAnalysisPanel {
    pub fn render_sections(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        layout: ReplaySectionLayout,
    ) -> ReplayPanelSections {
        let palette = ui_design::Palette::for_appearance(window.appearance());
        let standalone = layout == ReplaySectionLayout::Standalone;
        let preview = layout == ReplaySectionLayout::Preview;
        let compact_workspace = standalone && window.viewport_size().height < px(820.);
        if standalone && !self.filter_drawer_explicit {
            self.filter_drawer_open = false;
        }
        let filter_drawer_open = standalone && self.filter_drawer_open;
        let rerun_unavailable = self.rerun_unavailable_reason();
        let rerun_short_reason = rerun_unavailable.as_deref().map(rerun_short_reason);
        let rerun_hint = self.rerun_hint_text_for(rerun_unavailable.is_none());
        let can_request =
            self.controller.can_interact() && self.controller.pending_request().is_none();
        let snapshot = self.controller.snapshot().cloned();
        let timeline = snapshot.as_ref().map(|snapshot| &snapshot.timeline);
        let draft_filters = self.controller.draft_filters().cloned();
        let filter_validation = draft_filters.as_ref().and_then(|filters| {
            snapshot.as_ref().and_then(|snapshot| {
                filters
                    .validate(
                        snapshot.timeline.sensor_time_range.as_exclusive_range(),
                        snapshot.timeline.geometry,
                    )
                    .err()
            })
        });
        let filters_can_apply =
            can_request && self.controller.filters_dirty() && filter_validation.is_none();
        let filters_dirty = self.controller.filters_dirty();
        let filter_count = draft_filters
            .as_ref()
            .map_or(0, |filters| filters.filters.len());
        for index in 0..filter_count.min(MAX_FILTER_COUNT) {
            if self.filter_row_focus[index].is_focused(window) {
                self.filter_scroll.scroll_to_item(index);
            }
        }
        let mut filter_rows = Vec::new();
        if let Some(filters) = draft_filters.as_ref() {
            for (index, filter) in filters.filters.iter().enumerate() {
                let kind = filter.kind();
                let selected = self.selected_filter == Some(index);
                let stage_counts = if filters_dirty {
                    None
                } else {
                    snapshot
                        .as_ref()
                        .and_then(|snapshot| snapshot.filter_counts.as_ref())
                        .and_then(|counts| counts.stages.get(index))
                        .filter(|stage| stage.filter == kind)
                };
                let mut row = div()
                    .id(ElementId::Name(format!("replay-filter-row-{index}").into()))
                    .debug_selector(move || format!("replay-filter-row-{index}"))
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .p_1()
                    .flex_shrink_0()
                    .border(rems(0.0625))
                    .border_color(rgb(if selected {
                        palette.accent
                    } else {
                        palette.border
                    }))
                    .rounded_md()
                    .bg(rgb(if selected {
                        palette.inset
                    } else {
                        palette.surface
                    }))
                    .child(
                        div()
                            .id(ElementId::Name(
                                format!("replay-filter-select-{index}").into(),
                            ))
                            .debug_selector(move || format!("replay-filter-select-{index}"))
                            .accessibility_id(format!("replay-filter-select-{index}"))
                            .track_focus(&self.filter_row_focus[index])
                            .tab_index(0)
                            .tab_stop(can_request)
                            .role(Role::Button)
                            .aria_label(format!(
                                "{} · {}, {} — edit parameters, filter {} of {filter_count}",
                                index + 1,
                                kind.label(),
                                filter.summary(),
                                index + 1
                            ))
                            .aria_selected(selected)
                            .aria_description(if selected {
                                "Selected. Its parameters are shown beside the chain."
                            } else {
                                "Select to edit its parameters."
                            })
                            .focus_visible(|style| style.border_color(rgb(palette.accent)))
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .px_1()
                            .py(rems(0.125))
                            .rounded_sm()
                            .when(can_request, |button| {
                                button
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgb(palette.inset)))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.activate(PanelAction::SelectFilter(index), cx);
                                    }))
                                    .on_key_down(cx.listener(
                                        move |this, event: &KeyDownEvent, _, cx| {
                                            if !event.is_held
                                                && matches!(
                                                    event.keystroke.key.as_str(),
                                                    "enter" | "space"
                                                )
                                            {
                                                this.activate(PanelAction::SelectFilter(index), cx);
                                                cx.stop_propagation();
                                            }
                                        },
                                    ))
                            })
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(format!(
                                "{} · {}",
                                index + 1,
                                kind.label()
                            )))
                            .child(
                                div()
                                    .font_family(ui_design::METRIC_FONT_FAMILY)
                                    .text_size(rems(ui_design::METRIC_FONT_SIZE_REM))
                                    .text_color(rgb(palette.secondary))
                                    .child(filter.summary()),
                            )
                            .when_some(stage_counts, |button, counts| {
                                button.child(
                                    div()
                                        .font_family(ui_design::METRIC_FONT_FAMILY)
                                        .text_size(rems(ui_design::METRIC_FONT_SIZE_REM))
                                        .text_color(rgb(palette.secondary))
                                        .child(format!(
                                            "Applied · kept {} · rejected {}",
                                            format_count(counts.retained_count),
                                            format_count(counts.rejected_count)
                                        )),
                                )
                            }),
                    )
                    .child(compact_button(
                        format!("replay-filter-disable-{index}"),
                        "Turn Off",
                        format!("Turn off {}, filter {}", kind.label(), index + 1),
                        can_request,
                        false,
                        PanelAction::DisableFilter(index),
                        palette,
                        cx,
                    ))
                    .child(compact_button(
                        format!("replay-filter-move-up-{index}"),
                        "Up",
                        format!("Move up {}, filter {}", kind.label(), index + 1),
                        can_request && index > 0,
                        false,
                        PanelAction::MoveFilterUp(index),
                        palette,
                        cx,
                    ))
                    .child(compact_button(
                        format!("replay-filter-move-down-{index}"),
                        "Down",
                        format!("Move down {}, filter {}", kind.label(), index + 1),
                        can_request && index + 1 < filters.filters.len(),
                        false,
                        PanelAction::MoveFilterDown(index),
                        palette,
                        cx,
                    ))
                    .child(compact_button(
                        format!("replay-filter-remove-{index}"),
                        "Remove",
                        format!("Remove {} from the draft chain", kind.label()),
                        can_request,
                        false,
                        PanelAction::RemoveFilter(index),
                        palette,
                        cx,
                    ));
                if filters_dirty {
                    row = row.aria_description(
                        "Draft filter. Counts appear after this chain is applied.",
                    );
                }
                filter_rows.push(row);
            }
        }

        let mut disabled_rows = Vec::new();
        for (index, disabled) in self.disabled_filters.iter().enumerate() {
            let kind = disabled.spec.kind();
            let still_applied = snapshot.as_ref().is_some_and(|snapshot| {
                snapshot
                    .filters
                    .filters
                    .iter()
                    .any(|filter| filter.kind() == kind)
            });
            disabled_rows.push(
                div()
                    .id(ElementId::Name(
                        format!("replay-filter-disabled-row-{index}").into(),
                    ))
                    .debug_selector(move || format!("replay-filter-disabled-row-{index}"))
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .p_1()
                    .flex_shrink_0()
                    .border(rems(0.0625))
                    .border_color(rgb(palette.border))
                    .rounded_md()
                    .bg(rgb(palette.surface))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .px_1()
                            .py(rems(0.125))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(palette.secondary))
                                    .child(format!("Off · {}", kind.label())),
                            )
                            .child(
                                div()
                                    .font_family(ui_design::METRIC_FONT_FAMILY)
                                    .text_size(rems(ui_design::METRIC_FONT_SIZE_REM))
                                    .text_color(rgb(palette.secondary))
                                    .child(format!(
                                        "{} · {}",
                                        disabled.spec.summary(),
                                        if still_applied {
                                            "removed on Apply"
                                        } else {
                                            "not applied"
                                        }
                                    )),
                            ),
                    )
                    .child(compact_button(
                        format!("replay-filter-enable-{index}"),
                        "Turn On",
                        format!("Turn on {} in the draft chain", kind.label()),
                        can_request && filter_count < MAX_FILTER_COUNT,
                        false,
                        PanelAction::EnableFilter(index),
                        palette,
                        cx,
                    ))
                    .child(compact_button(
                        format!("replay-filter-forget-{index}"),
                        "Remove",
                        format!("Remove the turned-off {} filter", kind.label()),
                        can_request,
                        false,
                        PanelAction::RemoveDisabledFilter(index),
                        palette,
                        cx,
                    )),
            );
        }

        let filter_editor = self.selected_filter_index().and_then(|index| {
            let filters = draft_filters.as_ref()?;
            let filter = filters.filters.get(index)?;
            let kind = filter.kind();
            let mut editor = div()
                .id("replay-filter-editor")
                .debug_selector(|| "replay-filter-editor".to_owned())
                .role(Role::Group)
                .aria_label("Selected filter parameters")
                .flex_1()
                .min_w(rems(0.0))
                .min_h(rems(0.0))
                .flex()
                .flex_col()
                .gap_1()
                .p_1()
                .border(rems(0.0625))
                .border_color(rgb(palette.border))
                .rounded_md()
                .bg(rgb(palette.surface))
                .track_focus(&self.edit_focus)
                .tab_stop(false)
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if !this.edit_focus.is_focused(window)
                        && !this
                            .filter_field_focus
                            .iter()
                            .any(|handle| handle.is_focused(window))
                    {
                        return;
                    }
                    if let Some(field) = this.editing_filter {
                        this.filter_field_key(field, event, window, cx);
                    }
                }))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("Editing · {}", kind.label())),
                        )
                        .child(compact_button(
                            "replay-filter-editor-close",
                            "Close",
                            "Close the filter editor".into(),
                            true,
                            false,
                            PanelAction::CloseFilterEditor,
                            palette,
                            cx,
                        )),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_end()
                        .gap_1()
                        .children(
                            filter_parameters(kind)
                                .iter()
                                .copied()
                                .map(|parameter| {
                                    let field = ReplayFilterField { index, parameter };
                                    let current = field.value(filters).unwrap_or_default();
                                    let editing = self.editing_filter == Some(field);
                                    let displayed = if editing {
                                        self.edit_buffer.clone()
                                    } else {
                                        current.clone()
                                    };
                                    let field_id = format!(
                                        "replay-filter-parameter-{index}-{}",
                                        parameter.key()
                                    );
                                    let debug_id = field_id.clone();
                                    let edit_click = field;
                                    div()
                                        .id(ElementId::Name(field_id.clone().into()))
                                        .debug_selector(move || debug_id.clone())
                                        .accessibility_id(field_id)
                                        .track_focus(
                                            &self.filter_field_focus[parameter.index()],
                                        )
                                        .tab_index(0)
                                        .tab_stop(can_request)
                                        .role(if editing { Role::TextInput } else { Role::Button })
                                        .aria_label(format!("{}: {current}", parameter.label()))
                                        .aria_value(displayed.clone())
                                        .aria_description(if editing {
                                            "Type digits. Press Return to keep this draft value or Escape to cancel."
                                        } else {
                                            "Press Return or click to edit this draft parameter. Apply filters sends the typed configuration."
                                        })
                                        .focus_visible(|style| {
                                            style.border_color(rgb(palette.accent))
                                        })
                                        .min_w_0()
                                        .flex_1()
                                        .px_2()
                                        .py_1()
                                        .border(rems(0.0625))
                                        .border_color(rgb(if editing {
                                            palette.accent
                                        } else {
                                            palette.border
                                        }))
                                        .rounded_md()
                                        .bg(rgb(palette.inset))
                                        .child(
                                            div()
                                                .w_full()
                                                .flex()
                                                .items_center()
                                                .gap_1()
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .text_color(rgb(palette.secondary))
                                                        .child(parameter.label()),
                                                )
                                                .child(div().child(displayed)),
                                        )
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.begin_filter_edit(edit_click, window, cx)
                                        }))
                                        .on_key_down(cx.listener(
                                            move |this, event: &KeyDownEvent, window, cx| {
                                                if this.editing_filter != Some(edit_click)
                                                    && event.keystroke.key.as_str() == "enter"
                                                {
                                                    this.begin_filter_edit(
                                                        edit_click, window, cx,
                                                    );
                                                    cx.stop_propagation();
                                                }
                                            },
                                        ))
                                }),
                        ),
                );
            if let ReplayFilterSpec::Polarity(polarity) = filter {
                editor = editor.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        .child(
                            compact_button(
                                format!("replay-filter-{index}-include-on"),
                                if polarity.include_on {
                                    "Exclude ON"
                                } else {
                                    "Include ON"
                                },
                                if polarity.include_on {
                                    "Exclude ON from this draft filter".into()
                                } else {
                                    "Include ON in this draft filter".into()
                                },
                                can_request,
                                polarity.include_on,
                                PanelAction::TogglePolarityOn(index),
                                palette,
                                cx,
                            )
                            .aria_description(
                                "ON polarity. Edits affect the draft only.",
                            ),
                        )
                        .child(
                            compact_button(
                                format!("replay-filter-{index}-include-off"),
                                if polarity.include_off {
                                    "Exclude OFF"
                                } else {
                                    "Include OFF"
                                },
                                if polarity.include_off {
                                    "Exclude OFF from this draft filter".into()
                                } else {
                                    "Include OFF in this draft filter".into()
                                },
                                can_request,
                                polarity.include_off,
                                PanelAction::TogglePolarityOff(index),
                                palette,
                                cx,
                            )
                            .aria_description(
                                "OFF polarity. Edits affect the draft only.",
                            ),
                        ),
                );
            }
            Some(editor)
        });

        let cursor_now = Instant::now();
        self.controller.ensure_playback_cursor_clock_at(cursor_now);
        let cursor_us = self.controller.displayed_cursor_us_at(cursor_now);
        let cursor_animating = self.controller.cursor_animation_active_at(cursor_now);
        self.schedule_cursor_animation(cursor_animating, window, cx);
        let (cursor_marker, selection_marker) = timeline.map_or((None, None), |timeline| {
            let bounds = timeline.sensor_time_range;
            let cursor_us = cursor_us.unwrap_or(timeline.cursor_us);
            let cursor_ratio = bounds.fraction_at(u128::from(cursor_us));
            let range = self
                .range_drag
                .and_then(|drag| drag.range(bounds))
                .or_else(|| timeline.selection().ok().flatten());
            let selection = range.map(|range| {
                (
                    bounds.fraction_at(u128::from(range.start_us)) as f32,
                    bounds.fraction_at(range.end_us_exclusive) as f32,
                )
            });
            (Some(cursor_ratio as f32), selection)
        });
        let timeline_available = timeline.is_some();
        let position_us = timeline.map(|timeline| {
            timeline
                .sensor_time_range
                .elapsed_us(cursor_us.unwrap_or(timeline.cursor_us))
        });
        let duration_us = timeline.map(|timeline| timeline.sensor_time_range.span_us());
        let current_time_label = position_us.map_or_else(
            || "Unavailable".to_owned(),
            |position_us| self.time_unit.format(position_us),
        );
        let duration_label = duration_us.map_or_else(
            || "Unavailable".to_owned(),
            |duration_us| self.time_unit.format(duration_us),
        );
        let cursor_label = timeline.map_or_else(
            || "No replay position".to_owned(),
            |timeline| {
                let bounds = timeline.sensor_time_range;
                let position_us = bounds.elapsed_us(cursor_us.unwrap_or(timeline.cursor_us));
                format!(
                    "{} of {}",
                    self.time_unit.format(position_us),
                    self.time_unit.format(bounds.span_us())
                )
            },
        );
        let track_geometry = self.track_geometry.clone();
        let track_bounds = self.track_bounds.clone();
        let activity_bars = timeline.map_or_else(Vec::new, |timeline| {
            let bin_count = timeline.activity_on.len();
            if bin_count == 0 || bin_count != timeline.activity_off.len() {
                return Vec::new();
            }
            let maximum = timeline
                .activity_on
                .iter()
                .chain(timeline.activity_off.iter())
                .copied()
                .max()
                .unwrap_or(0);
            if maximum == 0 {
                return Vec::new();
            }
            let scale =
                |value: u32| (f64::from(value).ln_1p() / f64::from(maximum).ln_1p() * 15.0) as f32;
            let width = 1.0 / bin_count as f32;
            let mut bars = Vec::with_capacity(bin_count * 2);
            for index in 0..bin_count {
                let left = index as f32 * width;
                let on_height = scale(timeline.activity_on[index]);
                let off_height = scale(timeline.activity_off[index]);
                if on_height > 0.0 {
                    bars.push(
                        div()
                            .absolute()
                            .left(relative(left))
                            .w(relative(width))
                            .top(px(18.0 - on_height))
                            .h(px(on_height))
                            .bg(rgb(0xffb800)),
                    );
                }
                if off_height > 0.0 {
                    bars.push(
                        div()
                            .absolute()
                            .left(relative(left))
                            .w(relative(width))
                            .top(rems(1.125))
                            .h(px(off_height))
                            .bg(rgb(0x00cdff)),
                    );
                }
            }
            bars
        });
        let scrubber = div()
            .id("replay-timeline-scrubber")
            .accessibility_id("replay-timeline-scrubber")
            .debug_selector(|| "replay-timeline-scrubber".to_owned())
            .track_focus(&self.focus_handle)
            .tab_index(0)
            .tab_stop(can_request && timeline_available)
            .role(Role::Slider)
            .aria_label("Replay scrubber")
            .aria_value(cursor_label)
            .aria_description(format!(
                "Drag or scroll to seek. {}",
                self.playback_shortcuts.describe()
            ))
            .when_some(timeline, |bar, timeline| {
                let bounds = timeline.sensor_time_range;
                let relative_cursor = bounds.elapsed_us(cursor_us.unwrap_or(timeline.cursor_us));
                bar.aria_numeric_value(relative_cursor as f64)
                    .aria_min_numeric_value(0.0)
                    .aria_max_numeric_value(bounds.span_us() as f64)
            })
            .focus_visible(|style| style.border_color(rgb(palette.accent)))
            .relative()
            .w_full()
            .h(rems(0.75))
            .flex_shrink_0()
            .cursor_pointer()
            .overflow_hidden()
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(rems(0.3125))
                    .h(rems(0.125))
                    .bg(rgb(palette.border)),
            )
            .when_some(cursor_marker, |bar, x| {
                bar.child(
                    div()
                        .absolute()
                        .left(relative(x))
                        .ml(rems(-0.125))
                        .top_0()
                        .w(rems(0.25))
                        .h_full()
                        .rounded_sm()
                        .bg(rgb(palette.text)),
                )
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    if this.controller.begin_scrub().is_ok() {
                        this.scroll_seek.clear();
                        let result = this.scrub_at_x(event.position.x.into(), cx);
                        this.message = result.err().map(|error| error.to_string());
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left)
                    && this.controller.scrub_in_progress()
                {
                    if let Err(error) = this.scrub_at_x(event.position.x.into(), cx) {
                        this.message = Some(error.to_string());
                    }
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, window, cx| {
                    this.finish_scrub(event.position.x.into(), window, cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, window, cx| {
                    this.finish_scrub(event.position.x.into(), window, cx);
                }),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                if this.scrub_by_scroll(event, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(|this, event, _, cx| this.timeline_key(event, cx)));

        let track = div()
            .id("replay-timeline-track")
            .accessibility_id("replay-timeline-track")
            .debug_selector(|| "replay-timeline-track".to_owned())
            .role(Role::Group)
            .aria_label("Playback range")
            .aria_description(
                "ON orange above, OFF cyan below. Drag to select a playback range; drag an edge to adjust it or the middle to move it.",
            )
            .relative()
            .w_full()
            .h(rems(ui_design::TIMELINE_TRACK_HEIGHT_REM))
            .flex_shrink_0()
            .cursor_crosshair()
            .overflow_hidden()
            .child(
                canvas(
                    move |bounds, _, _| {
                        track_geometry.set(TimelineTrackGeometry {
                            left: bounds.origin.x.into(),
                            width: bounds.size.width.into(),
                        });
                        track_bounds.set(Some([
                            bounds.origin.x.into(),
                            bounds.origin.y.into(),
                            bounds.size.width.into(),
                            bounds.size.height.into(),
                        ]));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top_0()
                    .h_full()
                    .bg(rgb(palette.inset)),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(rems(1.0625))
                    .h(rems(0.0625))
                    .bg(rgb(palette.border)),
            )
            .children(activity_bars)
            .when_some(selection_marker, |track, (start, end)| {
                track
                    .child(
                        div()
                            .absolute()
                            .left(relative(start))
                            .top_0()
                            .w(relative((end - start).max(0.0)))
                            .h_full()
                            .bg(rgb(palette.accent).opacity(0.16))
                            .cursor(CursorStyle::ResizeLeftRight)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.begin_range_drag(
                                        event.position.x.into(),
                                        RangeDragMode::Move,
                                        cx,
                                    );
                                }),
                            ),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(relative(start))
                            .ml(rems(-0.21875))
                            .top_0()
                            .w(rems(0.4375))
                            .h_full()
                            .rounded_sm()
                            .bg(rgb(palette.accent))
                            .cursor(CursorStyle::ResizeLeftRight)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.begin_range_drag(
                                        event.position.x.into(),
                                        RangeDragMode::MoveIn,
                                        cx,
                                    );
                                }),
                            ),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(relative(end))
                            .ml(rems(-0.21875))
                            .top_0()
                            .w(rems(0.4375))
                            .h_full()
                            .rounded_sm()
                            .bg(rgb(palette.accent))
                            .cursor(CursorStyle::ResizeLeftRight)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.begin_range_drag(
                                        event.position.x.into(),
                                        RangeDragMode::MoveOut,
                                        cx,
                                    );
                                }),
                            ),
                    )
                    .when(self.range_drag.is_none(), |track| {
                        track.child(
                            div()
                                .id("replay-range-clear")
                                .debug_selector(|| "replay-range-clear".to_owned())
                                .role(Role::Button)
                                .aria_label("Clear playback range")
                                .absolute()
                                .left(relative((start + end) / 2.0))
                                .ml(rems(-0.4375))
                                .top(rems(0.0625))
                                .w(rems(0.875))
                                .h(rems(0.875))
                                .rounded_full()
                                .bg(rgb(palette.accent))
                                .text_color(rgb(0xffffff))
                                .text_size(px(10.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .child("×")
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.activate(PanelAction::ClearRange, cx);
                                    }),
                                ),
                        )
                    })
            })
            .on_mouse_down(MouseButton::Left, cx.listener(|this, event: &MouseDownEvent, _, cx| {
                this.begin_range_drag(event.position.x.into(), RangeDragMode::New, cx);
            }))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left) {
                    this.update_range_drag(event.position.x.into(), cx);
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, cx| {
                this.finish_range_drag(cx);
            }))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, cx| {
                this.finish_range_drag(cx);
            }));

        let current = snapshot.as_ref();
        let gate = self.gate_text();
        let applied_counts = current.and_then(|snapshot| snapshot.filter_counts.as_ref());
        let (counts_total, count_stages) = applied_counts.map_or_else(
            || (None, Vec::new()),
            |counts_value| {
                let (total, stages) = filter_count_lines(counts_value);
                (Some(total), stages)
            },
        );
        let counts_empty = current.map_or_else(
            || "Counts appear when replay connects.".to_owned(),
            |snapshot| {
                if snapshot.filters.filters.is_empty() {
                    "No filters applied. Counts match the source.".into()
                } else {
                    "Apply the draft to measure per-filter counts.".into()
                }
            },
        );

        let applied_filters_label = current.map_or_else(
            || "Applied · unavailable".to_owned(),
            |snapshot| {
                if snapshot.filters.filters.is_empty() {
                    "Applied · none".into()
                } else {
                    format!(
                        "Applied · {}",
                        snapshot
                            .filters
                            .kind_order()
                            .iter()
                            .map(|kind| kind.label())
                            .collect::<Vec<_>>()
                            .join(" → ")
                    )
                }
            },
        );
        let draft_order = draft_filters.as_ref().map(|filters| {
            filters
                .kind_order()
                .iter()
                .map(|kind| kind.label())
                .collect::<Vec<_>>()
                .join(" → ")
        });
        let draft_label = draft_filters.as_ref().map_or_else(
            || "Draft · unavailable".to_owned(),
            |filters| {
                if filters.filters.is_empty() {
                    "Draft · none".into()
                } else if filters_dirty {
                    format!(
                        "Draft · changed · {}",
                        draft_order.as_deref().unwrap_or_default()
                    )
                } else {
                    "Draft · matches applied".into()
                }
            },
        );
        let bypass_label = current
            .filter(|snapshot| snapshot.filters_bypassed)
            .map(|_| "Bypassed · original events pass through");
        let apply_reason = if !can_request {
            if self.controller.pending_request().is_some() {
                "Waiting for the current replay change…".to_owned()
            } else {
                self.gate_text()
            }
        } else if filter_validation.is_some() {
            "Fix the filter values before applying.".to_owned()
        } else {
            String::new()
        };
        let out_point = timeline.and_then(ReplayTimelineDescriptor::out_point_us_exclusive);
        let in_point = timeline.and_then(ReplayTimelineDescriptor::in_point_us);
        let selected_range = timeline.and_then(|timeline| timeline.selection().ok().flatten());
        let derived_export_ready = current.is_some_and(|snapshot| {
            !snapshot.filters.filters.is_empty() && !self.controller.filters_dirty()
        });
        let export_enabled = can_request
            && selected_range.is_some()
            && !self.controller.host.export_directory.as_os_str().is_empty()
            && (self.export_mode == ClipExportMode::OriginalEvents || derived_export_ready);
        let native_job_active = self.native_event_job_snapshot.status.is_active();
        let native_job_enabled = rerun_unavailable.is_none();
        let native_job_status = match &self.native_event_job_snapshot.status {
            native_event_job::NativeEventJobStatus::Idle => String::new(),
            native_event_job::NativeEventJobStatus::Starting => "Starting event processing…".into(),
            native_event_job::NativeEventJobStatus::Running {
                stage,
                percent,
                completed_bytes,
                total_bytes,
            } => {
                let label = match stage.as_str() {
                    "validate" => "Validating MCAP and source identity",
                    "export" => "Writing event and trigger arrays",
                    "analyze" => "Building Rerun event views",
                    "finalize" => "Finalizing and syncing output",
                    _ => stage,
                };
                let progress = percent.map_or_else(
                    || format!("{completed_bytes} / {total_bytes} bytes"),
                    |percent| format!("{percent}% · {completed_bytes} / {total_bytes} bytes"),
                );
                format!("{label} · {progress}")
            }
            native_event_job::NativeEventJobStatus::CancelRequested => {
                "Cancelling; waiting for cleanup.".into()
            }
            native_event_job::NativeEventJobStatus::Completed { summary } => {
                format!("Completed · {summary}")
            }
            native_event_job::NativeEventJobStatus::Cancelled { message } => {
                format!("Cancelled · {message}")
            }
            native_event_job::NativeEventJobStatus::Failed { message } => {
                format!("Failed · {message}")
            }
        };
        let native_job_is_export = self.native_event_job_snapshot.kind
            == Some(native_event_job::NativeEventJobKind::ExportArrays);
        let rerun_error = if native_job_is_export {
            None
        } else if let native_event_job::NativeEventJobStatus::Failed { message } =
            &self.native_event_job_snapshot.status
        {
            Some(message.clone())
        } else if let crate::rerun_link::LinkStatus::Waiting(message) = self.rerun_link.status() {
            Some(message)
        } else {
            None
        };
        let (rerun_coverage_label, rerun_sampling_label, rerun_counts_label) =
            match self.native_event_job_snapshot.kind {
                Some(native_event_job::NativeEventJobKind::InspectInterval { .. }) => (
                    "Selected interval",
                    "Exact event rows",
                    format!("{MAX_DISPLAYED_EVENTS_PER_POLARITY} per polarity"),
                ),
                Some(native_event_job::NativeEventJobKind::AnalyzeRerun { start_us, .. })
                    if start_us > 0 =>
                {
                    (
                        "Current position onward",
                        "Sampled per polarity",
                        "Not downsampled".into(),
                    )
                }
                _ => (
                    "Whole recording",
                    "Sampled per polarity",
                    "Not downsampled".into(),
                ),
            };
        let rerun_coverage = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .child(detail_row("Coverage", rerun_coverage_label, palette))
            .child(detail_row("Sampling", rerun_sampling_label, palette))
            .child(detail_row("Counts", rerun_counts_label, palette));
        let rerun_source = self.native_source_path.as_ref().map_or_else(
            || "No recording selected".to_owned(),
            |path| path.display().to_string(),
        );
        let rerun_details = rerun_details_text(self.native_event_job_snapshot.kind, &rerun_source);
        let export_pending = self.controller.pending_request().is_some_and(|request| {
            matches!(&request.operation, ReplayOperation::ExportClip { .. })
        });
        let export_cancel_requested = self.controller.export_cancel_requested();
        let export_progress_row = self.controller.export_progress().cloned().map(|progress| {
            let mut row = div()
                .id("replay-export-progress")
                .role(Role::Status)
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .gap_2()
                .text_color(rgb(palette.secondary))
                .child(format!(
                    "Clip export · input {} events/{} triggers · selected {} events/{} triggers · {} decoded bytes · {} payload bytes",
                    progress.input_events,
                    progress.input_triggers,
                    progress.selected_events,
                    progress.selected_triggers,
                    progress.decoded_sensor_bytes,
                    progress.output_payload_bytes
                ));
            if export_pending {
                row = row.child(action_button(
                    "replay-export-cancel",
                    if export_cancel_requested { "Cancelling…" } else { "Cancel Export" },
                    self.controller.can_cancel_export(),
                    false,
                    PanelAction::CancelExport,
                    palette,
                    cx,
                ));
            }
            row
        });
        let export_mode_hint = match self.export_mode {
            ClipExportMode::OriginalEvents => None,
            ClipExportMode::FilteredDerived if self.controller.filters_dirty() => {
                Some("Apply the filter draft first.")
            }
            ClipExportMode::FilteredDerived if !derived_export_ready => {
                Some("Add and apply at least one filter.")
            }
            ClipExportMode::FilteredDerived => None,
        };
        let filter_kinds = [
            (
                ReplayFilterKind::TemporalRange,
                "Add Temporal Range",
                "Adds a sensor-time range to the draft.",
            ),
            (
                ReplayFilterKind::SpatialRoi,
                "Add Spatial ROI",
                "Adds a pixel rectangle to the draft.",
            ),
            (
                ReplayFilterKind::Polarity,
                "Add Polarity",
                "Adds ON and OFF selection to the draft.",
            ),
            (
                ReplayFilterKind::PerPixelRefractory,
                "Add Per-Pixel Refractory",
                "Adds a per-pixel refractory interval to the draft.",
            ),
            (
                ReplayFilterKind::SpatiotemporalNeighbor,
                "Add Spatiotemporal Neighbor",
                "Adds a neighbor time window and radius to the draft.",
            ),
        ];
        let filter_controls = filter_kinds
            .into_iter()
            .map(|(kind, label, description)| {
                let in_chain = !self.filter_kind_available(kind);
                let parked = self
                    .disabled_filters
                    .iter()
                    .any(|disabled| disabled.spec.kind() == kind);
                let enabled = can_request && !in_chain && self.has_filter_room();
                let hint = if in_chain {
                    "Already in the draft chain."
                } else if !self.has_filter_room() {
                    "The chain has five filters. Turn one off first."
                } else if parked {
                    "Turns this filter back on in the draft chain."
                } else {
                    description
                };
                action_button(
                    kind.add_element_id(),
                    label,
                    enabled,
                    false,
                    PanelAction::AddFilter(kind),
                    palette,
                    cx,
                )
                .aria_description(hint)
            })
            .collect::<Vec<_>>();
        let export_modes = vec![
            action_button(
                "replay-export-mode-original",
                "Original events",
                can_request,
                self.export_mode == ClipExportMode::OriginalEvents,
                PanelAction::SelectExportMode(ClipExportMode::OriginalEvents),
                palette,
                cx,
            )
            .aria_description("Exports the selected range as recorded."),
            action_button(
                "replay-export-mode-derived",
                "Filtered derived",
                can_request,
                self.export_mode == ClipExportMode::FilteredDerived,
                PanelAction::SelectExportMode(ClipExportMode::FilteredDerived),
                palette,
                cx,
            )
            .aria_description("Exports the selected range after the applied filters."),
        ];
        let timeline_summary = timeline.map_or_else(
            || "Sensor-time range unavailable".to_owned(),
            |timeline| format_bounds(timeline.sensor_time_range),
        );
        let cursor_summary = timeline.map_or_else(
            || "Unavailable".to_owned(),
            |timeline| format!("{} µs", timeline.cursor_us),
        );
        let applied_cursor_value = timeline.map_or_else(
            || "Unavailable".to_owned(),
            |timeline| {
                self.time_unit
                    .format(timeline.sensor_time_range.elapsed_us(timeline.cursor_us))
            },
        );
        let range_summary = selected_range.map_or_else(
            || "Not set".to_owned(),
            |range| {
                let start_us = u128::from(range.start_us);
                let end_us = range.end_us_exclusive;
                let bounds = timeline.map(|timeline| timeline.sensor_time_range);
                format!(
                    "{}–{} · length {}",
                    self.time_unit.format(
                        bounds.map_or(start_us, |bounds| { bounds.elapsed_boundary_us(start_us) })
                    ),
                    self.time_unit
                        .format(bounds.map_or(end_us, |bounds| bounds.elapsed_boundary_us(end_us))),
                    self.time_unit.format(end_us.saturating_sub(start_us))
                )
            },
        );
        let in_point_summary = in_point.map_or_else(
            || "Not set".into(),
            |time| {
                let elapsed = timeline.map_or_else(
                    || u128::from(time),
                    |timeline| timeline.sensor_time_range.elapsed_us(time),
                );
                self.time_unit.format(elapsed)
            },
        );
        let out_point_summary = out_point.map_or_else(
            || "Not set".into(),
            |time| {
                let elapsed = timeline.map_or(time, |timeline| {
                    timeline.sensor_time_range.elapsed_boundary_us(time)
                });
                format!("{} (exclusive)", self.time_unit.format(elapsed))
            },
        );
        let applied_filters_summary = current.map_or_else(
            || "Unavailable".into(),
            |snapshot| {
                if snapshot.filters.filters.is_empty() {
                    "None".into()
                } else {
                    snapshot
                        .filters
                        .filters
                        .iter()
                        .map(|filter| format!("{} ({})", filter.kind().label(), filter.summary()))
                        .collect::<Vec<_>>()
                        .join(" → ")
                }
            },
        );
        let scrub_latency = self
            .developer_mode
            .then(|| self.controller.last_scrub_paint_latency())
            .flatten()
            .map(|latency| format!("{} ms", latency.as_millis()));
        let clip_selection_value =
            selected_range.map_or_else(|| "Not set".to_owned(), format_range);
        let technical_details = div()
            .id("replay-technical-details")
            .debug_selector(|| "replay-technical-details".to_owned())
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .text_size(rems(ui_design::METRIC_FONT_SIZE_REM))
            .child(detail_row("Sensor time range", timeline_summary, palette))
            .child(detail_row(
                "Applied filters",
                applied_filters_summary,
                palette,
            ))
            .child(detail_row("Cursor", cursor_summary, palette))
            .child(detail_row("Clip selection", clip_selection_value, palette))
            .child(detail_row(
                "Applied position",
                applied_cursor_value,
                palette,
            ))
            .when_some(scrub_latency, |details, latency| {
                details.child(detail_row("Seek-to-paint latency", latency, palette))
            })
            .child(detail_row("In point", in_point_summary, palette))
            .child(detail_row("Out point", out_point_summary, palette));
        let export_destination = self
            .controller
            .export_destination(self.export_mode)
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "Set an in and out point".into());
        let status = self.message.clone().unwrap_or(gate);

        let rerun_link_reason = self.rerun_link_unavailable_reason();
        let rerun_link_enabled =
            self.native_event_job_snapshot.viewer_endpoint.is_some() && timeline.is_some();
        let filter_rail_label = {
            let mut label = if filter_count == 0 {
                "Filters · 0".to_owned()
            } else if filters_dirty {
                format!("Filters · {filter_count} draft")
            } else {
                format!("Filters · {filter_count} applied")
            };
            if !self.disabled_filters.is_empty() {
                label.push_str(&format!(" · {} off", self.disabled_filters.len()));
            }
            label
        };
        let filter_drawer_toggle_label = if filter_drawer_open {
            "Hide Filters".to_owned()
        } else {
            filter_rail_label
        };
        let compact_rerun_label = rerun_short_reason.map_or_else(
            || "Open in Rerun".to_owned(),
            |reason| format!("Open in Rerun · {reason}"),
        );
        let compact_rerun_description = rerun_unavailable
            .as_deref()
            .unwrap_or("Opens the selected MCAP in the packaged Rerun viewer.");
        let filter_drawer_accessible = format!(
            "{filter_drawer_toggle_label}. Show or hide the filter chain and Apply Filters."
        );
        let compact_analysis_bar = div()
            .id("replay-compact-actions")
            .debug_selector(|| "replay-compact-actions".to_owned())
            .role(Role::Group)
            .aria_label("Replay actions")
            .w_full()
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(compact_button(
                "replay-native-analysis",
                compact_rerun_label.clone(),
                format!("{compact_rerun_label}. {compact_rerun_description}"),
                native_job_enabled,
                false,
                PanelAction::AnalyzeNativeReplay,
                palette,
                cx,
            ))
            .when(selected_range.is_some(), |bar| {
                bar.child(compact_button(
                    "replay-native-selected-observation",
                    "Open Selection",
                    "Open selection in Rerun for the selected interval".into(),
                    native_job_enabled,
                    false,
                    PanelAction::InspectSelectedReplay,
                    palette,
                    cx,
                ))
            })
            .when(self.rerun_link.enabled() || rerun_link_enabled, |bar| {
                bar.child(compact_button(
                    "replay-rerun-link",
                    if self.rerun_link.enabled() {
                        "Unlink Playback"
                    } else {
                        "Link Playback"
                    },
                    "Follow the replay cursor in Rerun".into(),
                    rerun_link_enabled,
                    self.rerun_link.enabled(),
                    PanelAction::ToggleRerunLink,
                    palette,
                    cx,
                ))
            })
            .child(compact_button(
                "replay-filter-drawer-toggle",
                filter_drawer_toggle_label,
                filter_drawer_accessible,
                true,
                filter_drawer_open,
                PanelAction::ToggleFilterDrawer,
                palette,
                cx,
            ))
            .child(compact_button(
                "replay-secondary-tools-toggle",
                "Export and Details",
                "Shows clip export, event arrays and technical details.".into(),
                true,
                self.secondary_tools_open,
                PanelAction::ToggleSecondaryTools,
                palette,
                cx,
            ));
        let rerun_actions = div()
            .id("replay-native-event-tools")
            .debug_selector(|| "replay-native-event-tools".to_owned())
            .aria_description(
                rerun_hint
                    .unwrap_or_else(|| "Open, link or inspect the recording in Rerun.".into()),
            )
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .border(rems(0.0625))
            .border_color(rgb(palette.border))
            .rounded_md()
            .bg(rgb(palette.surface))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("replay-native-event-heading")
                            .role(Role::Heading)
                            .aria_level(3)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Rerun inspection"),
                    )
                    .child(
                        div()
                            .id("replay-rerun-clock-status")
                            .debug_selector(|| "replay-rerun-clock-status".to_owned())
                            .role(Role::Status)
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .text_color(rgb(if rerun_error.is_some() {
                                palette.danger
                            } else {
                                palette.secondary
                            }))
                            .child(self.rerun_status_label())
                            .when_some(rerun_unavailable.as_deref(), |status, reason| {
                                status.child(
                                    div()
                                        .id("replay-rerun-unavailable")
                                        .debug_selector(|| "replay-rerun-unavailable".to_owned())
                                        .aria_label("Open in Rerun unavailable")
                                        .child(format!(
                                            "· {}",
                                            rerun_short_reason.unwrap_or(reason)
                                        )),
                                )
                            }),
                    )
                    .child(
                        action_button(
                            "replay-native-analysis",
                            "Open in Rerun",
                            native_job_enabled,
                            false,
                            PanelAction::AnalyzeNativeReplay,
                            palette,
                            cx,
                        )
                        .aria_description(
                            rerun_unavailable
                                .as_deref()
                                .unwrap_or("Opens the selected MCAP in the packaged Rerun viewer."),
                        ),
                    )
                    .child(
                        action_button(
                            "replay-native-selected-observation",
                            "Open Selection",
                            native_job_enabled && selected_range.is_some(),
                            false,
                            PanelAction::InspectSelectedReplay,
                            palette,
                            cx,
                        )
                        .aria_description(if selected_range.is_some() {
                            "Opens the selected sensor-time interval with exact event rows."
                        } else {
                            "Set an in and out point first."
                        }),
                    )
                    .child(
                        action_button(
                            "replay-rerun-link",
                            if self.rerun_link.enabled() {
                                "Unlink Playback"
                            } else {
                                "Link Playback"
                            },
                            rerun_link_enabled,
                            self.rerun_link.enabled(),
                            PanelAction::ToggleRerunLink,
                            palette,
                            cx,
                        )
                        .aria_description(
                            rerun_link_reason
                                .unwrap_or("Follows the replay cursor in the open Rerun viewer."),
                        ),
                    )
                    .child(
                        action_button(
                            "replay-rerun-details-toggle",
                            if self.rerun_details_open {
                                "Hide Details"
                            } else {
                                "Show Details"
                            },
                            true,
                            self.rerun_details_open,
                            PanelAction::ToggleRerunDetails,
                            palette,
                            cx,
                        )
                        .aria_expanded(self.rerun_details_open),
                    )
                    .when(native_job_active && !native_job_is_export, |row| {
                        row.child(action_button(
                            "replay-native-cancel",
                            if matches!(
                                &self.native_event_job_snapshot.status,
                                native_event_job::NativeEventJobStatus::CancelRequested
                            ) {
                                "Cancelling…"
                            } else {
                                "Cancel Rerun"
                            },
                            !matches!(
                                &self.native_event_job_snapshot.status,
                                native_event_job::NativeEventJobStatus::CancelRequested
                            ),
                            false,
                            PanelAction::CancelNativeJob,
                            palette,
                            cx,
                        ))
                    }),
            )
            .when_some(rerun_error, |actions, message| {
                actions.child(
                    div()
                        .id("replay-native-job-status")
                        .debug_selector(|| "replay-native-job-status".to_owned())
                        .role(Role::Status)
                        .aria_label("Rerun error")
                        .w_full()
                        .min_w_0()
                        .text_color(rgb(palette.danger))
                        .child(message),
                )
            })
            .when(self.rerun_details_open, |actions| {
                actions.child(
                    div()
                        .id("replay-rerun-details")
                        .debug_selector(|| "replay-rerun-details".to_owned())
                        .w_full()
                        .min_w_0()
                        .max_h(rems(8.))
                        .overflow_y_scroll()
                        .font_family(ui_design::METRIC_FONT_FAMILY)
                        .text_size(rems(ui_design::METRIC_FONT_SIZE_REM))
                        .line_height(px(18.))
                        .text_color(rgb(palette.secondary))
                        .child(rerun_details)
                        .when(
                            !self.native_event_job_snapshot.diagnostics.is_empty(),
                            |details| {
                                details.child(self.native_event_job_snapshot.diagnostics.clone())
                            },
                        ),
                )
            });

        let event_arrays_export = div()
            .id("replay-native-array-export")
            .debug_selector(|| "replay-native-array-export".to_owned())
            .w_full()
            .min_w_0()
            .border_t(rems(0.0625))
            .border_color(rgb(palette.border))
            .pt_2()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Event arrays"),
                    )
                    .child(action_button(
                        "replay-native-export",
                        "Export Arrays",
                        self.native_export_enabled(),
                        false,
                        PanelAction::ExportNativeReplay,
                        palette,
                        cx,
                    ))
                    .when(native_job_active && native_job_is_export, |row| {
                        row.child(action_button(
                            "replay-native-cancel",
                            "Cancel Export",
                            !matches!(
                                &self.native_event_job_snapshot.status,
                                native_event_job::NativeEventJobStatus::CancelRequested
                            ),
                            false,
                            PanelAction::CancelNativeJob,
                            palette,
                            cx,
                        ))
                    }),
            )
            .when(native_job_is_export, |exports| {
                exports
                    .child(
                        div()
                            .id("replay-native-export-status")
                            .role(Role::Status)
                            .w_full()
                            .min_w_0()
                            .text_color(rgb(
                                if matches!(
                                    &self.native_event_job_snapshot.status,
                                    native_event_job::NativeEventJobStatus::Failed { .. }
                                ) {
                                    palette.danger
                                } else {
                                    palette.secondary
                                },
                            ))
                            .child(native_job_status),
                    )
                    .when_some(
                        self.native_event_job_snapshot.destination.as_ref(),
                        |exports, path| {
                            exports
                                .child(div().w_full().min_w_0().child(path.display().to_string()))
                        },
                    )
            });

        let time_unit_menu = action_button(
            "replay-time-unit-menu",
            format!("{} ▾", self.time_unit.label()),
            true,
            self.time_unit_menu_open,
            PanelAction::ToggleTimeUnitMenu,
            palette,
            cx,
        )
        .aria_label(format!(
            "Time display unit, {}",
            self.time_unit.accessible_label()
        ))
        .aria_description("Open the time display unit choices")
        .aria_expanded(self.time_unit_menu_open)
        .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
        .py(rems(0.0));
        let time_unit_controls = div()
            .id("replay-time-unit-controls")
            .aria_label("Replay time display units")
            .flex()
            .flex_shrink_0()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(time_unit_menu)
            .when(self.time_unit_menu_open, |controls| {
                controls.child(
                    div()
                        .id("replay-time-units")
                        .aria_label("Replay time display unit choices")
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .children(ReplayTimeUnit::ALL.into_iter().enumerate().map(
                            |(index, unit)| {
                                action_button(
                                    unit.element_id(),
                                    unit.label(),
                                    true,
                                    self.time_unit == unit,
                                    PanelAction::SelectTimeUnit(unit),
                                    palette,
                                    cx,
                                )
                                .track_focus(&self.time_unit_focus[index])
                                .aria_label(unit.accessible_label())
                                .aria_description(if self.time_unit == unit {
                                    "Selected"
                                } else {
                                    "Not selected"
                                })
                                .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
                                .py(rems(0.0))
                            },
                        )),
                )
            });

        let selected_rate = timeline.map_or(DEFAULT_PLAYBACK_RATE, |timeline| timeline.rate);
        let selected_rate_label = ReplayRate::ALL
            .iter()
            .find(|rate| (selected_rate - rate.value()).abs() <= f64::EPSILON)
            .map_or_else(
                || format!("{selected_rate}x"),
                |rate| rate.label().to_owned(),
            );
        let speed_button = action_button(
            "replay-speed-menu",
            speed_menu_label(&selected_rate_label),
            can_request && timeline_available,
            self.speed_menu_open,
            PanelAction::ToggleSpeedMenu,
            palette,
            cx,
        )
        .aria_label(format!("Playback speed, {selected_rate_label}"))
        .aria_description("Open playback speed choices")
        .min_h(rems(ui_design::CONTROL_MIN_HEIGHT_REM))
        .w(rems(4.5))
        .px_2()
        .py_2();
        let speed_choices = div()
            .id("replay-speed-choices")
            .aria_label("Playback speed choices")
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .children(ReplayRate::ALL.into_iter().map(|rate| {
                let selected = (selected_rate - rate.value()).abs() <= f64::EPSILON;
                action_button(
                    rate.element_id(),
                    rate.label(),
                    can_request && timeline_available,
                    selected,
                    PanelAction::SelectRate(rate),
                    palette,
                    cx,
                )
                .aria_label(rate.accessible_label())
                .aria_description(if selected {
                    "Selected playback speed"
                } else {
                    "Select playback speed"
                })
                .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
                .px_1()
                .py(rems(0.0))
            }));

        let counts_block = div()
            .id("replay-filter-counts")
            .debug_selector(|| "replay-filter-counts".to_owned())
            .role(Role::Status)
            .aria_label("Applied filter counts")
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .text_color(rgb(palette.secondary))
            .child(counts_total.unwrap_or_else(|| counts_empty.clone()))
            .children(count_stages.into_iter().map(|line| {
                div()
                    .font_family(ui_design::METRIC_FONT_FAMILY)
                    .text_size(rems(ui_design::METRIC_FONT_SIZE_REM))
                    .child(line)
            }));
        let editor_slot = filter_editor.unwrap_or_else(|| {
            div()
                .id("replay-filter-editor-hint")
                .flex_1()
                .min_w(rems(0.0))
        });
        let filter_section = div()
            .id("replay-filter-rail")
            .debug_selector(|| "replay-filter-rail".to_owned())
            .role(Role::Group)
            .aria_label("Analysis filters")
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .border(rems(0.0625))
            .border_color(rgb(palette.border))
            .rounded_md()
            .bg(rgb(palette.inset))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("replay-filter-heading")
                            .role(Role::Heading)
                            .aria_level(3)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Filters"),
                    )
                    .child(
                        compact_button(
                            "replay-filter-add-toggle",
                            "Add",
                            "Add a filter to the draft.".into(),
                            can_request && draft_filters.is_some(),
                            self.filter_choices_open,
                            PanelAction::ToggleFilterChoices,
                            palette,
                            cx,
                        )
                        .aria_expanded(self.filter_choices_open),
                    )
                    .when(standalone && !compact_workspace, |header| {
                        header.child(compact_button(
                            "replay-filter-drawer-hide",
                            "Hide",
                            "Hide the filter chain".into(),
                            true,
                            false,
                            PanelAction::ToggleFilterDrawer,
                            palette,
                            cx,
                        ))
                    }),
            )
            .child(
                div()
                    .id("replay-filter-state")
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .child(
                        div()
                            .text_color(rgb(palette.secondary))
                            .child(applied_filters_label),
                    )
                    .child(
                        div()
                            .text_color(rgb(if filters_dirty {
                                palette.accent
                            } else {
                                palette.secondary
                            }))
                            .child(draft_label),
                    )
                    .when_some(bypass_label, |state, label| {
                        state.child(div().text_color(rgb(palette.warning)).child(label))
                    }),
            )
            .when(self.filter_choices_open, |section| {
                section.child(
                    div()
                        .id("replay-filter-choices")
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        .children(filter_controls),
                )
            })
            .child(
                div()
                    .id("replay-filter-action-bar")
                    .debug_selector(|| "replay-filter-action-bar".to_owned())
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        action_button(
                            "replay-filter-apply",
                            "Apply Filters",
                            filters_can_apply,
                            true,
                            PanelAction::ApplyFilters,
                            palette,
                            cx,
                        )
                        .w_full(),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .gap_1()
                            .child(
                                action_button(
                                    "replay-filter-reset",
                                    "Reset",
                                    can_request,
                                    false,
                                    PanelAction::ResetFilters,
                                    palette,
                                    cx,
                                )
                                .flex_1(),
                            )
                            .child(
                                action_button(
                                    "replay-filter-bypass",
                                    if current.is_some_and(|snapshot| snapshot.filters_bypassed) {
                                        "Resume"
                                    } else {
                                        "Bypass"
                                    },
                                    can_request && current.is_some(),
                                    current.is_some_and(|snapshot| snapshot.filters_bypassed),
                                    PanelAction::ToggleBypass,
                                    palette,
                                    cx,
                                )
                                .flex_1(),
                            ),
                    )
                    .when(!apply_reason.is_empty(), |bar| {
                        bar.child(
                            div()
                                .id("replay-filter-apply-reason")
                                .role(Role::Status)
                                .aria_label("Filter apply status")
                                .w_full()
                                .min_w(rems(0.0))
                                .text_color(rgb(if filter_validation.is_some() {
                                    palette.danger
                                } else {
                                    palette.secondary
                                }))
                                .child(apply_reason),
                        )
                    }),
            )
            .child(counts_block)
            .when_some(filter_validation, |section, error| {
                section.child(
                    div()
                        .id("replay-filter-validation")
                        .role(Role::Alert)
                        .w_full()
                        .min_w_0()
                        .text_color(rgb(palette.danger))
                        .child(format!("Filter validation · {error}")),
                )
            })
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .items_start()
                    .gap_1()
                    .when(!standalone, |row| row.flex_col().items_stretch())
                    .child(
                        div()
                            .id("replay-filter-chain")
                            .debug_selector(|| "replay-filter-chain".to_owned())
                            .role(Role::Group)
                            .aria_label("Filter chain, ordered draft and turned-off filters")
                            .flex_1()
                            .min_w(rems(0.0))
                            .max_h(rems(ui_design::FILTER_CHAIN_MAX_HEIGHT_REM))
                            .overflow_y_scroll()
                            .track_scroll(&self.filter_scroll)
                            .flex()
                            .flex_col()
                            .gap_1()
                            .children(filter_rows)
                            .children(disabled_rows),
                    )
                    .child(editor_slot),
            );

        let secondary_tools = div()
            .id("replay-secondary-tools")
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .when(standalone && !compact_workspace, |tools| {
                tools.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            action_button(
                                "replay-secondary-tools-toggle",
                                if self.secondary_tools_open {
                                    "Hide Export and Details"
                                } else {
                                    "Export and Details"
                                },
                                true,
                                self.secondary_tools_open,
                                PanelAction::ToggleSecondaryTools,
                                palette,
                                cx,
                            )
                            .aria_description(
                                "Clip export, event arrays, Rerun coverage and technical replay details.",
                            )
                            .aria_expanded(self.secondary_tools_open),
                        ),
                )
            })
            .when(!standalone || self.secondary_tools_open, |tools| {
                tools.child(
                    div()
                        .id("replay-secondary-tools-content")
                        .debug_selector(|| "replay-secondary-tools-content".to_owned())
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_2()
                        .border(rems(0.0625))
                        .border_color(rgb(palette.border))
                        .rounded_md()
                        .bg(rgb(palette.surface))
                        .child(
                            div()
                                .id("replay-export-heading")
                                .role(Role::Heading)
                                .aria_level(3)
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Export selected clip"),
                        )
                        .child(detail_row(
                            "Destination",
                            export_destination,
                            palette,
                        ))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .children(export_modes),
                        )
                        .child(action_button(
                            "replay-export-clip",
                            "Export Clip",
                            export_enabled,
                            true,
                            PanelAction::ExportClip,
                            palette,
                            cx,
                        ))
                        .when_some(export_progress_row, |tools, row| tools.child(row))
                        .when(
                            export_pending && self.controller.export_progress().is_none(),
                            |tools| {
                                tools.child(
                                    div()
                                        .id("replay-export-preparing")
                                        .role(Role::Status)
                                        .text_color(rgb(palette.secondary))
                                        .child("Preparing clip export…"),
                                )
                            },
                        )
                        .when_some(export_mode_hint, |tools, message| {
                            tools.child(
                                div()
                                    .id("replay-export-mode-hint")
                                    .w_full()
                                    .min_w_0()
                                    .text_color(rgb(palette.secondary))
                                    .child(message),
                            )
                        })
                        .child(event_arrays_export)
                        .child(
                            div()
                                .id("replay-technical-heading")
                                .role(Role::Heading)
                                .aria_level(3)
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Technical details"),
                        )
                        .child(
                            div()
                                .id("replay-rerun-coverage")
                                .w_full()
                                .min_w_0()
                                .text_color(rgb(palette.secondary))
                                .child(rerun_coverage),
                        )
                        .child(technical_details),
                )
            });

        let time_edit_error = self
            .time_edit
            .as_ref()
            .and_then(|session| session.error.clone());
        let time_edit_input = self.time_edit.as_ref().map(|session| session.input.clone());
        let time_editable = self.controller.can_interact() && timeline_available;
        let current_time_control = if let Some(input) = time_edit_input {
            div()
                .id("replay-time-edit")
                .debug_selector(|| "replay-time-edit".to_owned())
                .w(rems(10.5))
                .flex_shrink_0()
                .child(input)
        } else {
            let focus = self.time_display_focus.clone();
            let accessible_label =
                format!("Current replay time {current_time_label}. Edit the timecode to seek.");
            div()
                .id("replay-current-time")
                .debug_selector(|| "replay-current-time".to_owned())
                .accessibility_id("replay-current-time")
                .track_focus(&focus)
                .tab_index(0)
                .tab_stop(time_editable)
                .role(Role::Button)
                .aria_label(accessible_label)
                .aria_description(
                    "Click or press Enter to edit. Use 00:01.250 or 12.5. Return seeks; Escape cancels.",
                )
                .aria_keyshortcuts("Enter")
                .focus_visible(|style| style.border_color(rgb(palette.accent)))
                .w(rems(10.5))
                .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_between()
                .gap_1()
                .px_1()
                .border(rems(0.0625))
                .border_color(rgb(if time_editable {
                    palette.border
                } else {
                    palette.disabled
                }))
                .rounded_sm()
                .bg(rgb(palette.inset))
                .text_color(rgb(if time_editable {
                    palette.text
                } else {
                    palette.disabled_text
                }))
                .when(time_editable, |control| {
                    control
                        .cursor_pointer()
                        .hover(|style| style.border_color(rgb(palette.accent)))
                })
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .child(current_time_label),
                )
                .child(div().text_color(rgb(palette.secondary)).child("✎"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.begin_time_edit(window, cx);
                }))
                .on_key_down(cx.listener(
                    |this, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key.as_str() == "enter" && !event.is_held {
                            this.begin_time_edit(window, cx);
                            cx.stop_propagation();
                        }
                    },
                ))
        };
        let duration_display = div()
            .id("replay-duration")
            .debug_selector(|| "replay-duration".to_owned())
            .aria_label(format!("Replay duration {duration_label}"))
            .min_w(rems(0.0))
            .flex_shrink_0()
            .text_color(rgb(palette.secondary))
            .child(duration_label);
        let time_values = div()
            .min_w(rems(0.0))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(current_time_control)
            .child(div().text_color(rgb(palette.secondary)).child("/"))
            .child(duration_display)
            .child(time_unit_controls);
        let time_edit_error_display = time_edit_error.map(|error| {
            div()
                .id("replay-time-edit-error")
                .debug_selector(|| "replay-time-edit-error".to_owned())
                .role(Role::Alert)
                .aria_label("Replay timecode error")
                .w_full()
                .min_w_0()
                .text_color(rgb(palette.danger))
                .child(error)
        });
        let time_range_block = if preview {
            div()
                .id("replay-time-range")
                .aria_label("Replay position and source duration")
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .min_w(rems(0.0))
                .flex_shrink_1()
                .font_family(ui_design::METRIC_FONT_FAMILY)
                .text_size(rems(ui_design::METRIC_FONT_SIZE_REM))
                .line_height(px(20.))
                .font_weight(FontWeight::MEDIUM)
                .child(time_values)
                .when_some(time_edit_error_display, |block, error| block.child(error))
        } else {
            div()
                .id("replay-time-range")
                .aria_label("Replay position and source duration")
                .w(rems(16.25))
                .when(compact_workspace, |block| block.w(rems(14.25)))
                .min_h(rems(3.0))
                .flex()
                .flex_col()
                .flex_shrink_0()
                .font_family(ui_design::METRIC_FONT_FAMILY)
                .text_size(rems(ui_design::METRIC_FONT_SIZE_REM))
                .line_height(px(20.))
                .font_weight(FontWeight::MEDIUM)
                .child(time_values)
                .when_some(time_edit_error_display, |block, error| block.child(error))
        };
        let step_back = action_button(
            "replay-step-back",
            STEP_BACK_LABEL,
            can_request
                && timeline
                    .and_then(|timeline| timeline.previous_step_target_us)
                    .is_some(),
            false,
            PanelAction::StepBackward,
            palette,
            cx,
        );
        let playback_intent = timeline.map(|timeline| {
            PlaybackIntent::for_playback(
                timeline.playing,
                timeline.playback_loop,
                cursor_us.unwrap_or(timeline.cursor_us),
                timeline.sensor_time_range.end_us_inclusive,
            )
        });
        let playback_label = playback_intent.unwrap_or(PlaybackIntent::Play);
        let play_pause = action_button(
            "replay-play-pause",
            playback_label.text(),
            can_request && timeline_available,
            true,
            PanelAction::TogglePlayback,
            palette,
            cx,
        )
        .w(rems(ui_design::REPLAY_PLAY_CONTROL_WIDTH_REM))
        .justify_center();
        let step_forward = action_button(
            "replay-step-forward",
            STEP_FORWARD_LABEL,
            can_request
                && timeline
                    .and_then(|timeline| timeline.next_step_target_us)
                    .is_some(),
            false,
            PanelAction::StepForward,
            palette,
            cx,
        );
        let range_controls = div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(
                div()
                    .id("replay-selected-range")
                    .flex_1()
                    .min_w(rems(0.0))
                    .font_family(ui_design::METRIC_FONT_FAMILY)
                    .text_size(rems(ui_design::METRIC_FONT_SIZE_REM))
                    .text_color(rgb(palette.secondary))
                    .child(range_summary),
            );
        let transport_status = Some(
            div()
                .id("replay-transport-status")
                .debug_selector(|| "replay-status".to_owned())
                .role(Role::Status)
                .aria_label("Replay status")
                .w_full()
                .min_w_0()
                .h(rems(1.8))
                .when(compact_workspace, |status| status.h(rems(1.5)))
                .flex_shrink_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .line_height(px(20.))
                .text_color(rgb(if self.controller.can_interact() {
                    palette.secondary
                } else {
                    palette.danger
                }))
                .child(status),
        );
        let transport_buttons = div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_center()
            .gap_2()
            .child(step_back)
            .child(play_pause)
            .child(speed_button)
            .child(step_forward);
        let mut transport = div()
            .id("replay-transport-section")
            .debug_selector(|| "replay-transport-section".to_owned())
            .role(Role::Group)
            .aria_label("Replay transport")
            .w_full()
            .min_w_0()
            .text_color(rgb(palette.text))
            .flex()
            .flex_col()
            .gap_1();
        let time_display = if preview {
            transport = transport.child(transport_buttons);
            Some(time_range_block.into_any_element())
        } else {
            transport = transport.child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(time_range_block)
                    .child(transport_buttons),
            );
            None
        };
        let mut transport = transport
            .when(self.speed_menu_open, |section| section.child(speed_choices))
            .when(compact_workspace, |section| {
                section.child(compact_analysis_bar)
            });
        let selection = if preview {
            transport =
                transport.when_some(transport_status, |section, status| section.child(status));
            Some(range_controls.into_any_element())
        } else {
            transport = transport
                .child(range_controls)
                .when_some(transport_status, |section, status| section.child(status));
            None
        };
        let transport = transport;
        let timeline_section = div()
            .id("replay-timeline-section")
            .debug_selector(|| "replay-timeline-section".to_owned())
            .role(Role::Group)
            .aria_label("Replay timeline")
            .w_full()
            .min_w_0()
            .text_color(rgb(palette.text))
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(scrubber)
                    .child(track),
            );
        ReplayPanelSections {
            time_display,
            transport: transport.into_any_element(),
            selection,
            timeline: timeline_section.into_any_element(),
            filters: filter_section.into_any_element(),
            export: div()
                .id("replay-export-section")
                .debug_selector(|| "replay-export-section".to_owned())
                .w_full()
                .min_w_0()
                .text_color(rgb(palette.text))
                .child(secondary_tools)
                .into_any_element(),
            rerun: rerun_actions.into_any_element(),
        }
    }
}

impl Render for ReplayAnalysisPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let compact_workspace = window.viewport_size().height < px(820.);
        let palette = ui_design::Palette::for_appearance(window.appearance());
        let sections = self.render_sections(window, cx, ReplaySectionLayout::Standalone);
        let filter_drawer_open = self.filter_drawer_open;
        div()
            .id("replay-analysis-panel")
            .debug_selector(|| "replay-analysis-panel".to_owned())
            .aria_label("Replay timeline, filters and Rerun actions")
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .border(rems(0.0625))
            .border_color(rgb(palette.border))
            .rounded_lg()
            .bg(rgb(palette.surface))
            .text_color(rgb(palette.text))
            .when(compact_workspace, |panel| panel.gap(rems(0.125)).p(px(6.)))
            .child(sections.transport)
            .child(sections.timeline)
            .when(!compact_workspace && !filter_drawer_open, |panel| {
                panel.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(compact_button(
                            "replay-filter-drawer-toggle",
                            "Filters",
                            "Show the filter chain and Apply Filters.".into(),
                            true,
                            false,
                            PanelAction::ToggleFilterDrawer,
                            palette,
                            cx,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w(rems(12.5))
                                .text_color(rgb(palette.secondary))
                                .child("Filters hidden. Reopen to edit or apply."),
                        ),
                )
            })
            .when(filter_drawer_open, |panel| panel.child(sections.filters))
            .when(!compact_workspace, |panel| panel.child(sections.rerun))
            .child(sections.export)
    }
}

impl Drop for ReplayAnalysisPanel {
    fn drop(&mut self) {
        let _ = self.native_event_job.cancel();
    }
}

impl ReplayAnalysisPanel {
    fn finish_scrub(&mut self, x: f32, _window: &mut Window, cx: &mut Context<'_, Self>) {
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
}

fn action_button(
    id: impl Into<String>,
    label: impl Into<String>,
    enabled: bool,
    selected: bool,
    action: PanelAction,
    palette: ui_design::Palette,
    cx: &mut Context<'_, ReplayAnalysisPanel>,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    let id = id.into();
    let accessibility_id = id.clone();
    let debug_id = id.clone();
    let stable_min_width = match action {
        PanelAction::TogglePlayback => Some(ui_design::REPLAY_PLAY_CONTROL_WIDTH_REM),
        PanelAction::StepBackward => Some(ui_design::REPLAY_STEP_BACK_WIDTH_REM),
        PanelAction::StepForward => Some(ui_design::REPLAY_STEP_FORWARD_WIDTH_REM),
        PanelAction::ToggleSpeedMenu => Some(ui_design::REPLAY_SPEED_MENU_WIDTH_REM),
        PanelAction::ToggleTimeUnitMenu => Some(ui_design::REPLAY_TIME_UNIT_MENU_WIDTH_REM),
        PanelAction::SelectTimeUnit(ReplayTimeUnit::Clock) => {
            Some(ui_design::REPLAY_TIME_UNIT_CLOCK_WIDTH_REM)
        }
        PanelAction::SelectTimeUnit(_) => Some(ui_design::REPLAY_TIME_UNIT_WIDTH_REM),
        PanelAction::SelectRate(_) => Some(ui_design::REPLAY_RATE_WIDTH_REM),
        _ => None,
    };
    let background = if !enabled {
        palette.disabled
    } else if selected {
        palette.accent
    } else {
        palette.surface
    };
    let foreground = if !enabled {
        palette.disabled_text
    } else if selected {
        palette.on_accent
    } else {
        palette.text
    };
    div()
        .id(ElementId::Name(id.into()))
        .debug_selector(move || debug_id.clone())
        .accessibility_id(accessibility_id)
        .tab_index(0)
        .tab_stop(enabled)
        .role(Role::Button)
        .aria_label(label.clone())
        .aria_keyshortcuts("Enter, Space")
        .focus_visible(|style| {
            style.border_color(rgb(if selected {
                palette.on_accent
            } else {
                palette.accent
            }))
        })
        .min_h(rems(ui_design::CONTROL_MIN_HEIGHT_REM))
        .when_some(stable_min_width, |button, width| {
            button.min_w(rems(width)).flex_shrink_0()
        })
        .flex()
        .items_center()
        .justify_center()
        .px_3()
        .py_2()
        .rounded_md()
        .border(rems(0.125))
        .border_color(rgb(if selected && enabled {
            palette.accent
        } else {
            palette.control_border
        }))
        .bg(rgb(background))
        .text_color(rgb(foreground))
        .font_weight(FontWeight::MEDIUM)
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .hover(|style| style.border_color(rgb(palette.accent)))
        })
        .child(label)
        .on_click(cx.listener(move |this, _, _, cx| {
            if enabled {
                this.activate(action, cx);
            }
        }))
        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
            if enabled
                && !event.is_held
                && matches!(event.keystroke.key.as_str(), "enter" | "space")
            {
                this.activate(action, cx);
                cx.stop_propagation();
            }
        }))
}

#[allow(clippy::too_many_arguments)]
fn compact_button(
    id: impl Into<String>,
    label: impl Into<String>,
    accessible_name: String,
    enabled: bool,
    selected: bool,
    action: PanelAction,
    palette: ui_design::Palette,
    cx: &mut Context<'_, ReplayAnalysisPanel>,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    let id = id.into();
    let accessibility_id = id.clone();
    let debug_id = id.clone();
    div()
        .id(ElementId::Name(id.into()))
        .debug_selector(move || debug_id.clone())
        .accessibility_id(accessibility_id)
        .tab_index(0)
        .tab_stop(enabled)
        .role(Role::Button)
        .aria_label(accessible_name)
        .aria_keyshortcuts("Enter, Space")
        .focus_visible(|style| style.border_color(rgb(palette.accent)))
        .min_h(rems(ui_design::QUIET_CONTROL_MIN_HEIGHT_REM))
        .min_w(rems(0.0))
        .flex()
        .items_center()
        .justify_center()
        .px_2()
        .py_1()
        .rounded_sm()
        .border(rems(0.0625))
        .border_color(rgb(if selected && enabled {
            palette.accent
        } else {
            palette.control_border
        }))
        .bg(rgb(if !enabled {
            palette.disabled
        } else if selected {
            palette.accent
        } else {
            palette.surface
        }))
        .text_color(rgb(if !enabled {
            palette.disabled_text
        } else if selected {
            palette.on_accent
        } else {
            palette.text
        }))
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .hover(|style| style.border_color(rgb(palette.accent)))
        })
        .child(label)
        .on_click(cx.listener(move |this, _, _, cx| {
            if enabled {
                this.activate(action, cx);
            }
        }))
        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
            if enabled
                && !event.is_held
                && matches!(event.keystroke.key.as_str(), "enter" | "space")
            {
                this.activate(action, cx);
                cx.stop_propagation();
            }
        }))
}

fn rerun_short_reason(reason: &str) -> &'static str {
    let lower = reason.to_lowercase();
    if lower.contains("stop recording") {
        "stop recording"
    } else if lower.contains("validated replay recording") {
        "no recording"
    } else if lower.contains("switch to replay") {
        "replay only"
    } else if lower.contains("viewer") {
        "check Rerun app"
    } else if lower.contains("source") || lower.contains("mcap") {
        "check source"
    } else if lower.contains("job") {
        "job running"
    } else {
        "unavailable"
    }
}

fn filter_count_lines(counts: &ReplayFilterCounts) -> (String, Vec<String>) {
    let total = format!(
        "Applied counts · input {} · retained {} · rejected {}",
        format_count(counts.input_count),
        format_count(counts.retained_count),
        format_count(counts.rejected_count)
    );
    let stages = counts
        .stages
        .iter()
        .map(|stage| {
            format!(
                "{} · {} kept · {} rejected",
                stage.filter.label(),
                format_count(stage.retained_count),
                format_count(stage.rejected_count)
            )
        })
        .collect();
    (total, stages)
}

fn format_count(value: u64) -> String {
    let digits = value.to_string();
    let first_group = digits.len() % 3;
    let mut output = String::with_capacity(digits.len() + digits.len() / 3);
    if first_group != 0 {
        output.push_str(&digits[..first_group]);
    }
    for group in digits.as_bytes()[first_group..].chunks(3) {
        if !output.is_empty() {
            output.push(',');
        }
        output.push_str(std::str::from_utf8(group).expect("decimal digits are UTF-8"));
    }
    output
}

fn format_range(range: SensorTimeRange) -> String {
    format!("[{}, {}) µs", range.start_us, range.end_us_exclusive)
}

fn detail_row(
    label: &'static str,
    value: impl IntoElement,
    palette: ui_design::Palette,
) -> gpui::Div {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .items_start()
        .gap_3()
        .child(
            div()
                .flex_none()
                .w(rems(7.0))
                .text_color(rgb(palette.secondary))
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .font_family(ui_design::METRIC_FONT_FAMILY)
                .text_color(rgb(palette.text))
                .child(value),
        )
}

fn format_relative_time(elapsed_us: u128) -> String {
    let total_seconds = elapsed_us / 1_000_000;
    let milliseconds = (elapsed_us % 1_000_000) / 1_000;
    let seconds = total_seconds % 60;
    let minutes = (total_seconds / 60) % 60;
    let hours = total_seconds / 3_600;
    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}.{milliseconds:03}")
    } else {
        format!("{minutes:02}:{seconds:02}.{milliseconds:03}")
    }
}

fn format_bounds(bounds: SensorTimeBounds) -> String {
    format!(
        "[{}, {}] µs inclusive",
        bounds.start_us, bounds.end_us_inclusive
    )
}

fn clip_output_path(
    input_path: &std::path::Path,
    output_directory: &std::path::Path,
    range: SensorTimeRange,
    mode: ClipExportMode,
    generation: ReplaySessionGeneration,
    request_id: ReplayRequestId,
) -> PathBuf {
    let stem = input_path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| "replay".into());
    output_directory.join(format!(
        "{stem}-clip-{}-{}-{}-g{}-r{}.mcap",
        range.start_us,
        range.end_us_exclusive,
        mode.producer_clip_type(),
        generation.0,
        request_id.0
    ))
}

fn format_roi_detail_line(roi: Option<SpatialRoi>) -> String {
    match roi {
        Some(roi) => format!(
            "\nSpatial ROI · X [{}, {}) · Y [{}, {}) px ({}×{} px, lossless stride 1 single-impulse view)",
            roi.x_min,
            roi.x_max_exclusive,
            roi.y_min,
            roi.y_max_exclusive,
            roi.width_px(),
            roi.height_px()
        ),
        None => "\nSpatial ROI · Automatic centered 32×32 px single-impulse ROI (or Shift-drag on preview to pick a custom patch)".into(),
    }
}

fn rerun_details_text(kind: Option<native_event_job::NativeEventJobKind>, source: &str) -> String {
    match kind {
        Some(native_event_job::NativeEventJobKind::AnalyzeRerun { start_us: 0, roi }) => format!(
            "Source · {source}\nStart · beginning of the recording{}\nRaw rows · Bounded overview sample per polarity across the whole recording; stride increases above {OVERVIEW_STRIDE} when validated event totals would exceed the display capacity\nCounts and rates · All decoded events in each 50 ms window\nTemporal selection · 50 ms cursor-relative window on sensor_time selecting logged event rows, not summed snapshots\nRerun reads the original file. Display transformations are not physical measurements.",
            format_roi_detail_line(roi)
        ),
        Some(native_event_job::NativeEventJobKind::AnalyzeRerun { start_us, roi }) => format!(
            "Source · {source}\nStart · {start_us} µs sensor time{}\nRaw rows · Bounded overview sample per polarity from the current position; stride increases above {OVERVIEW_STRIDE} when validated event totals would exceed the display capacity\nCounts and rates · All decoded events in each 50 ms window\nTemporal selection · 50 ms cursor-relative window on sensor_time selecting logged event rows, not summed snapshots\nRerun reads the original file. Display transformations are not physical measurements.",
            format_roi_detail_line(roi)
        ),
        Some(native_event_job::NativeEventJobKind::InspectInterval {
            start_us,
            end_us_exclusive,
            roi,
        }) => format!(
            "Source · {source}\nSensor interval · [{start_us}, {end_us_exclusive}) µs{}\nRaw rows · Exact events, stride 1, capacity {MAX_DISPLAYED_EVENTS_PER_POLARITY} per polarity and {MAX_DISPLAYED_TRIGGER_EDGES} trigger edges; exceeding capacity fails visibly\nTemporal selection · 50 ms cursor-relative window on sensor_time selecting logged event rows, not summed snapshots\nAxes · x/y sensor pixels, z relative milliseconds\nRerun reads the original file. Display transformations are not physical measurements.",
            format_roi_detail_line(roi)
        ),
        _ => format!(
            "Source · {source}\nRaw rows · Bounded overview sample per polarity across the whole recording; stride increases above {OVERVIEW_STRIDE} when validated event totals would exceed the display capacity\nCounts and rates · All decoded events in each 50 ms window\nTemporal selection · 50 ms cursor-relative window on sensor_time selecting logged event rows, not summed snapshots\nRerun reads the original file. Display transformations are not physical measurements."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    fn fake_rerun_application(label: &str) -> (PathBuf, PathBuf) {
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "pcap-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let application = root.join("Rerun.app");
        let executable = application.join("Contents/MacOS/Rerun");
        std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
        crate::install_test_child(&executable);
        (root, application)
    }

    fn snapshot() -> ReplayAnalysisSnapshot {
        ReplayAnalysisSnapshot {
            timeline: ReplayTimelineDescriptor {
                source_path: PathBuf::from("/recordings/source.mcap"),
                sensor_time_range: SensorTimeBounds::new(100, 300).unwrap(),
                cursor_us: 200,
                playing: false,
                playback_loop: false,
                playback: PlaybackSelection::Empty,
                previous_step_target_us: Some(180),
                next_step_target_us: Some(220),
                geometry: SensorGeometry {
                    width: 1280,
                    height: 720,
                },
                rate: DEFAULT_PLAYBACK_RATE,
                activity_on: Vec::new(),
                activity_off: Vec::new(),
            },
            filters: ReplayFilterChain::empty(),
            filters_bypassed: false,
            filter_counts: None,
        }
    }

    #[test]
    fn playback_selection_requires_ordered_committed_endpoints() {
        let bounds = SensorTimeBounds::new(100, 300).unwrap();
        assert_eq!(
            PlaybackSelection::from_endpoints(Some(150), Some(250)),
            Ok(PlaybackSelection::Committed(
                SensorTimeRange::new(150, 250).unwrap()
            ))
        );
        assert_eq!(
            PlaybackSelection::from_endpoints(Some(150), None),
            Ok(PlaybackSelection::InPoint { in_point_us: 150 })
        );
        assert_eq!(
            PlaybackSelection::from_endpoints(None, Some(250)),
            Ok(PlaybackSelection::OutPointExclusive {
                out_point_us_exclusive: 250
            })
        );
        assert_eq!(
            PlaybackSelection::from_endpoints(None, None),
            Ok(PlaybackSelection::Empty)
        );
        assert!(PlaybackSelection::from_endpoints(Some(250), Some(250)).is_err());
        assert!(PlaybackSelection::from_endpoints(Some(250), Some(150)).is_err());
        assert_eq!(
            PlaybackSelection::InPoint { in_point_us: 150 }.committed(),
            None
        );
        assert_eq!(
            PlaybackSelection::Committed(SensorTimeRange::new(150, 250).unwrap()).committed(),
            Some(SensorTimeRange::new(150, 250).unwrap())
        );
        assert!(PlaybackSelection::Empty.validate(bounds).is_ok());
        assert!(
            PlaybackSelection::InPoint { in_point_us: 99 }
                .validate(bounds)
                .is_err()
        );
        assert!(
            PlaybackSelection::OutPointExclusive {
                out_point_us_exclusive: 301
            }
            .validate(bounds)
            .is_ok()
        );
        let mut draft = snapshot();
        draft.timeline.playback = PlaybackSelection::InPoint { in_point_us: 150 };
        assert_eq!(draft.timeline.selection(), Ok(None));
        assert!(draft.validate().is_ok());
        draft.timeline.playback =
            PlaybackSelection::Committed(SensorTimeRange::new(150, 250).unwrap());
        assert_eq!(
            draft.timeline.selection(),
            Ok(Some(SensorTimeRange::new(150, 250).unwrap()))
        );
    }

    fn controller() -> ReplayAnalysisController {
        let mut controller = ReplayAnalysisController::default();
        controller.set_host_context(ReplayHostContext {
            source: Source::Replay,
            live_session_active: false,
            live_recording_active: false,
            replay_session_active: true,
            source_generation: Some(1),
            replay_analysis_error: None,
            replay_completed: false,
            export_directory: PathBuf::from("/exports"),
            recording_active: false,
        });
        assert!(
            controller
                .accept_timeline(ReplaySessionGeneration(3), snapshot())
                .unwrap()
        );
        controller
    }

    fn playing_controller(rate: f64) -> ReplayAnalysisController {
        let mut controller = controller();
        let mut playing = snapshot();
        playing.timeline.playing = true;
        playing.timeline.rate = rate;
        controller
            .accept_timeline(ReplaySessionGeneration(3), playing)
            .unwrap();
        controller
    }

    fn press_and_release_keys(window_cx: &mut gpui::VisualTestContext, keys: &'static str) {
        for key in keys.split_whitespace() {
            let keystroke = gpui::Keystroke::parse(key).unwrap();
            window_cx.simulate_event(gpui::KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            window_cx.simulate_event(gpui::KeyUpEvent { keystroke });
            window_cx.update(|window, app| window.draw(app).clear(app));
        }
    }

    fn clip_receipt(
        request: &ReplayAnalysisRequest,
        applied_filters_json: &str,
    ) -> ClipExportReceipt {
        let ReplayOperation::ExportClip {
            range,
            mode,
            output_path,
            ..
        } = &request.operation
        else {
            panic!("expected a typed clip-export request")
        };
        ClipExportReceipt {
            input_identity: ClipInputIdentity {
                path: request.input_path.clone(),
                device: 1,
                inode: 2,
                size_bytes: 4096,
                modified_ns: 3,
                capture_id: Some("fixture-capture".into()),
            },
            output_path: output_path.clone(),
            start_sensor_time_us: range.start_us,
            end_sensor_time_us_exclusive: range.end_us_exclusive,
            clip_type: *mode,
            events_written: 24,
            triggers_written: 2,
            decoded_sensor_bytes: 384,
            output_payload_bytes: 128,
            output_file_bytes: 256,
            applied_filters_json: applied_filters_json.into(),
        }
    }

    fn dispatched_request(controller: &mut ReplayAnalysisController) -> ReplayAnalysisRequest {
        let mut requests = controller.take_requests();
        assert_eq!(requests.len(), 1);
        let request = requests.remove(0);
        assert!(controller.mark_dispatched(request.generation, request.request_id));
        request
    }

    fn applied(
        controller: &mut ReplayAnalysisController,
        request: &ReplayAnalysisRequest,
        snapshot: ReplayAnalysisSnapshot,
    ) -> bool {
        controller.receive_result(ReplayAnalysisResult {
            generation: request.generation,
            request_id: request.request_id,
            outcome: ReplayAnalysisOutcome::Applied {
                snapshot,
                temporal_state_reset: request.operation.requires_temporal_reset(),
            },
        })
    }

    fn temporal_chain() -> ReplayFilterChain {
        ReplayFilterChain {
            filters: vec![ReplayFilterSpec::TemporalRange(TemporalRangeFilter {
                start_us: 120,
                end_us_exclusive: 300,
            })],
        }
    }

    fn temporal_counts() -> ReplayFilterCounts {
        ReplayFilterCounts {
            input_count: 10_000,
            retained_count: 6_000,
            rejected_count: 4_000,
            stages: vec![ReplayFilterStageCounts {
                filter: ReplayFilterKind::TemporalRange,
                input_count: 10_000,
                retained_count: 6_000,
                rejected_count: 4_000,
            }],
        }
    }

    fn temporary_mcap(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("pcap-n51-36-7-{}-{name}.mcap", std::process::id()));
        std::fs::write(&path, b"fixture").unwrap();
        path
    }

    fn controller_with_applied_temporal_chain() -> ReplayAnalysisController {
        let mut controller = controller();
        let chain = temporal_chain();
        controller.replace_draft_filters(chain.clone()).unwrap();
        assert!(controller.filters_dirty());
        controller.request_apply_filters().unwrap();
        let request = dispatched_request(&mut controller);
        let mut applied_snapshot = snapshot();
        applied_snapshot.filters = chain;
        applied_snapshot.filter_counts = Some(temporal_counts());
        applied_snapshot.validate().unwrap();
        assert!(applied(&mut controller, &request, applied_snapshot));
        controller
    }

    #[test]
    fn source_relocation_updates_the_active_replay_path() {
        let mut controller = controller();
        let relocated_path = PathBuf::from("/recordings/renamed.mcap");
        let request_id = controller
            .request_source_relocation(relocated_path.clone())
            .unwrap()
            .unwrap();
        let request = dispatched_request(&mut controller);
        assert_eq!(request.request_id, request_id);
        assert_eq!(request.input_path, relocated_path);
        assert!(matches!(
            &request.operation,
            ReplayOperation::RelocateSource { .. }
        ));
        let mut relocated = snapshot();
        relocated.timeline.source_path = relocated_path.clone();
        assert!(applied(&mut controller, &request, relocated));
        assert_eq!(
            controller.snapshot().unwrap().timeline.source_path,
            relocated_path
        );
    }

    #[test]
    fn source_relocation_waits_for_the_inflight_replay_request() {
        let mut controller = controller();
        controller.request_playback(true).unwrap();
        let relocated_path = PathBuf::from("/recordings/renamed.mcap");
        assert!(
            controller
                .request_source_relocation(relocated_path.clone())
                .unwrap()
                .is_none()
        );
        let playback = dispatched_request(&mut controller);
        let mut playing = snapshot();
        playing.timeline.playing = true;
        assert!(applied(&mut controller, &playback, playing));
        let relocation = dispatched_request(&mut controller);
        assert!(matches!(
            &relocation.operation,
            ReplayOperation::RelocateSource { .. }
        ));
        assert_eq!(relocation.input_path, relocated_path);
    }

    #[test]
    fn half_open_sensor_time_supports_the_uint64_exclusive_end() {
        let range = SensorTimeRange::new(u64::MAX - 1, SENSOR_TIME_END_EXCLUSIVE_MAX).unwrap();
        assert!(range.contains(u64::MAX - 1));
        assert!(range.contains(u64::MAX));
        assert!(!range.contains_boundary(u128::from(u64::MAX) - 2));
        assert!(range.contains_boundary(SENSOR_TIME_END_EXCLUSIVE_MAX));
        assert_eq!(range.last_sensor_time_us(), u64::MAX);
        assert!(SensorTimeRange::new(20, 20).is_err());
        assert!(SensorTimeRange::new(20, SENSOR_TIME_END_EXCLUSIVE_MAX + 1).is_err());
    }

    #[test]
    fn range_drag_selects_moves_and_resizes_inside_the_bounds() {
        let bounds = SensorTimeBounds::new(100, 1_000).unwrap();
        let select = RangeDrag {
            mode: RangeDragMode::New,
            anchor_us: 800,
            current_us: 200,
            original: None,
        };
        assert_eq!(
            select.range(bounds),
            Some(SensorTimeRange::new(200, 801).unwrap())
        );
        let original = SensorTimeRange::new(200, 601).unwrap();
        let moved = RangeDrag {
            mode: RangeDragMode::Move,
            anchor_us: 400,
            current_us: 500,
            original: Some(original),
        };
        assert_eq!(
            moved.range(bounds),
            Some(SensorTimeRange::new(300, 701).unwrap())
        );
        let resized_in = RangeDrag {
            mode: RangeDragMode::MoveIn,
            anchor_us: 0,
            current_us: 900,
            original: Some(original),
        };
        assert_eq!(
            resized_in.range(bounds),
            Some(SensorTimeRange::new(600, 601).unwrap())
        );
        let resized_out = RangeDrag {
            mode: RangeDragMode::MoveOut,
            anchor_us: 0,
            current_us: 100,
            original: Some(original),
        };
        assert_eq!(
            resized_out.range(bounds),
            Some(SensorTimeRange::new(200, 201).unwrap())
        );
        let click = RangeDrag {
            mode: RangeDragMode::New,
            anchor_us: 300,
            current_us: 300,
            original: None,
        };
        assert_eq!(click.range(bounds), None);
    }

    #[test]
    fn playing_preview_updates_the_display_without_rewriting_acknowledged_state() {
        let mut controller = controller();
        let mut playing = snapshot();
        playing.timeline.playing = true;
        controller
            .accept_timeline(ReplaySessionGeneration(3), playing)
            .unwrap();
        assert!(controller.preview_frame_painted(1, 235));
        assert_eq!(controller.snapshot().unwrap().timeline.cursor_us, 200);
        assert!(!controller.preview_frame_painted(1, 245));
        assert!(!controller.preview_frame_painted(2, 301));
    }

    #[test]
    fn playback_cursor_advances_with_elapsed_wall_clock_at_each_rate() {
        let anchor = Instant::now();
        let mut normal = playing_controller(1.0);
        normal.reset_playback_cursor_at(anchor);
        assert_eq!(normal.displayed_cursor_us_at(anchor), Some(200));
        assert_eq!(
            normal.displayed_cursor_us_at(anchor + Duration::from_micros(25)),
            Some(225)
        );
        assert!(normal.cursor_animation_active_at(anchor + Duration::from_micros(25)));

        let mut half = playing_controller(0.5);
        half.reset_playback_cursor_at(anchor);
        assert_eq!(
            half.displayed_cursor_us_at(anchor + Duration::from_micros(40)),
            Some(220)
        );

        assert_eq!(
            normal.displayed_cursor_us_at(anchor + Duration::from_micros(99)),
            Some(299)
        );
        assert_eq!(
            normal.displayed_cursor_us_at(anchor + Duration::from_micros(100)),
            Some(300)
        );
        assert_eq!(
            normal.displayed_cursor_us_at(anchor + Duration::from_secs(1)),
            Some(300)
        );
        assert!(!normal.cursor_animation_active_at(anchor + Duration::from_micros(100)));
    }

    #[test]
    fn pause_freezes_the_cursor_at_the_acknowledged_position() {
        let mut controller = playing_controller(1.0);
        let anchor = Instant::now();
        controller.reset_playback_cursor_at(anchor);
        let pause = controller.request_playback(false).unwrap();
        let request = dispatched_request(&mut controller);
        assert_eq!(request.request_id, pause);
        let mut paused = snapshot();
        paused.timeline.cursor_us = 225;
        paused.timeline.previous_step_target_us = Some(200);
        paused.timeline.next_step_target_us = Some(250);
        assert!(applied(&mut controller, &request, paused));
        assert_eq!(
            controller.displayed_cursor_us_at(anchor + Duration::from_secs(1)),
            Some(225)
        );
        assert!(!controller.cursor_animation_active_at(anchor + Duration::from_secs(1)));
    }

    #[test]
    fn playback_rate_change_reanchors_the_wall_clock() {
        let mut controller = playing_controller(1.0);
        let anchor = Instant::now();
        controller.reset_playback_cursor_at(anchor);
        let rate = controller.request_rate(0.5).unwrap();
        let request = dispatched_request(&mut controller);
        assert_eq!(request.request_id, rate);
        let mut changed = snapshot();
        changed.timeline.playing = true;
        changed.timeline.rate = 0.5;
        changed.timeline.cursor_us = 240;
        changed.timeline.previous_step_target_us = Some(220);
        changed.timeline.next_step_target_us = Some(260);
        assert!(applied(&mut controller, &request, changed));
        let reanchored = controller.playback_cursor_clock.unwrap();
        assert_eq!(reanchored.anchor_sensor_time_us, 240);
        assert_eq!(reanchored.rate, 0.5);
        assert!(reanchored.anchored_at >= anchor);
        assert_eq!(
            controller.displayed_cursor_us_at(reanchored.anchored_at + Duration::from_micros(40)),
            Some(260)
        );
    }

    #[test]
    fn frame_paint_does_not_reanchor_playback_but_explicit_seek_settles_once() {
        let mut controller = playing_controller(1.0);
        let anchor = Instant::now();
        controller.reset_playback_cursor_at(anchor);
        assert!(controller.preview_frame_painted(1, 260));
        let painted = controller.playback_cursor_clock.unwrap();
        assert_eq!(painted.anchor_sensor_time_us, 200);
        assert_eq!(
            controller.displayed_cursor_us_at(painted.anchored_at + Duration::from_micros(20)),
            Some(220)
        );

        controller.request_seek(150).unwrap();
        assert_eq!(controller.seek_settle_target_us, Some(150));
        assert!(!controller.preview_frame_painted(2, 280));
        assert_eq!(
            controller
                .playback_cursor_clock
                .unwrap()
                .anchor_sensor_time_us,
            200
        );

        let seek = dispatched_request(&mut controller);
        let mut sought = snapshot();
        sought.timeline.playing = true;
        sought.timeline.cursor_us = 150;
        sought.timeline.previous_step_target_us = Some(120);
        sought.timeline.next_step_target_us = Some(180);
        assert!(applied(&mut controller, &seek, sought));
        assert_eq!(controller.seek_settle_target_us, Some(150));
        assert!(!controller.preview_frame_painted(3, 280));
        assert!(controller.preview_frame_painted(4, 150));
        assert_eq!(controller.seek_settle_target_us, None);
        assert_eq!(
            controller
                .playback_cursor_clock
                .unwrap()
                .anchor_sensor_time_us,
            150
        );
    }

    #[test]
    fn scrub_target_wins_over_the_wall_clock_and_frame_anchoring() {
        let mut controller = playing_controller(1.0);
        let anchor = Instant::now();
        controller.reset_playback_cursor_at(anchor);
        controller.begin_scrub().unwrap();
        controller.update_scrub(150).unwrap();
        assert_eq!(
            controller.displayed_cursor_us_at(anchor + Duration::from_secs(1)),
            Some(150)
        );
        assert!(!controller.cursor_animation_active_at(anchor + Duration::from_secs(1)));
        assert!(!controller.preview_frame_painted(1, 280));
        assert_eq!(
            controller.displayed_cursor_us_at(anchor + Duration::from_secs(1)),
            Some(150)
        );
    }

    #[gpui::test]
    async fn play_again_at_end_requests_playback_instead_of_pause(cx: &mut TestAppContext) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        panel.update(window_cx, |panel, cx| {
            let mut controller = playing_controller(1.0);
            let timeline = &mut controller.connected.as_mut().unwrap().1.timeline;
            timeline.cursor_us = timeline.sensor_time_range.end_us_inclusive;
            panel.controller = controller;
            cx.notify();
        });
        panel.update(window_cx, |panel, cx| {
            panel.activate(PanelAction::TogglePlayback, cx);
        });
        panel.update(window_cx, |panel, _| {
            let requests = panel.controller.take_requests();
            assert_eq!(requests.len(), 1);
            assert!(matches!(
                requests[0].operation,
                ReplayOperation::SetPlayback { playing: true }
            ));
        });
    }

    #[gpui::test]
    async fn mounted_playback_cursor_requests_frames_only_while_animating(cx: &mut TestAppContext) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        panel.update(window_cx, |panel, cx| {
            let mut controller = playing_controller(1.0);
            controller
                .connected
                .as_mut()
                .unwrap()
                .1
                .timeline
                .sensor_time_range = SensorTimeBounds::new(100, 1_000_000_000).unwrap();
            controller.reset_playback_cursor_at(Instant::now());
            panel.controller = controller;
            cx.notify();
        });
        window_cx.simulate_resize(gpui::size(px(640.), px(480.)));
        window_cx.update(|window, app| window.draw(app).clear(app));
        assert_eq!(
            window_cx.update(|window, app| window.simulate_next_frame(app)),
            1
        );
        window_cx.update(|window, app| window.draw(app).clear(app));
        assert_eq!(
            window_cx.update(|window, app| window.simulate_next_frame(app)),
            1
        );

        panel.update(window_cx, |panel, cx| {
            panel.activate(PanelAction::TogglePlayback, cx);
        });
        let pause_request = panel.update(window_cx, |panel, cx| {
            let mut requests = panel.controller.take_requests();
            assert_eq!(requests.len(), 1);
            cx.notify();
            requests.remove(0)
        });
        panel.update(window_cx, |panel, cx| {
            assert!(
                panel
                    .controller
                    .mark_dispatched(pause_request.generation, pause_request.request_id)
            );
            let mut paused = snapshot();
            paused.timeline.playing = false;
            assert!(panel.receive_result(
                ReplayAnalysisResult {
                    generation: pause_request.generation,
                    request_id: pause_request.request_id,
                    outcome: ReplayAnalysisOutcome::Applied {
                        snapshot: paused,
                        temporal_state_reset: false,
                    },
                },
                cx,
            ));
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.update(|window, app| window.simulate_next_frame(app));
        window_cx.update(|window, app| window.draw(app).clear(app));
        assert_eq!(
            window_cx.update(|window, app| window.simulate_next_frame(app)),
            0
        );

        panel.update(window_cx, |panel, cx| {
            panel.set_host_context(ReplayHostContext::default(), cx);
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        assert_eq!(
            window_cx.update(|window, app| window.simulate_next_frame(app)),
            0
        );
    }

    #[test]
    fn sparse_scrub_acknowledgement_releases_the_latest_target_without_an_exact_event() {
        let mut controller = controller();
        controller.begin_scrub().unwrap();
        controller.update_scrub(141).unwrap();
        let first = dispatched_request(&mut controller);
        controller.update_scrub(261).unwrap();
        let mut first_snapshot = snapshot();
        first_snapshot.timeline.cursor_us = 141;
        first_snapshot.timeline.previous_step_target_us = Some(120);
        first_snapshot.timeline.next_step_target_us = Some(160);
        assert!(applied(&mut controller, &first, first_snapshot));
        let next = dispatched_request(&mut controller);
        assert_eq!(
            next.operation,
            ReplayOperation::Seek {
                sensor_time_us: 261,
                reset_temporal_state: true,
            }
        );
        controller.release_scrub().unwrap();
        assert!(!controller.preview_frame_painted(1, 140));
        let mut final_snapshot = snapshot();
        final_snapshot.timeline.cursor_us = 261;
        final_snapshot.timeline.previous_step_target_us = Some(240);
        final_snapshot.timeline.next_step_target_us = Some(280);
        assert!(applied(&mut controller, &next, final_snapshot));
        assert_eq!(controller.snapshot().unwrap().timeline.cursor_us, 261);
        assert!(controller.pending_request().is_none());
        assert_eq!(controller.scrub_target_us(), None);
        assert!(controller.last_scrub_paint_latency().is_none());
    }

    #[test]
    fn relative_replay_time_keeps_millisecond_digits_stable_across_unit_boundaries() {
        assert_eq!(format_relative_time(0), "00:00.000");
        assert_eq!(format_relative_time(59_999_999), "00:59.999");
        assert_eq!(format_relative_time(60_000_000), "01:00.000");
        assert_eq!(format_relative_time(3_600_000_000), "01:00:00.000");
    }

    #[test]
    fn selectable_time_units_preserve_microseconds_without_floating_point_rounding() {
        for (unit, expected) in [
            (ReplayTimeUnit::Clock, "00:01.234"),
            (ReplayTimeUnit::Seconds, "1.234567 s"),
            (ReplayTimeUnit::Milliseconds, "1234.567 ms"),
            (ReplayTimeUnit::Microseconds, "1234567 µs"),
        ] {
            assert_eq!(unit.format(1_234_567), expected);
        }
        assert_eq!(ReplayTimeUnit::Seconds.format(0), "0.000000 s");
        assert_eq!(ReplayTimeUnit::Milliseconds.format(999), "0.999 ms");
        assert_eq!(
            ReplayTimeUnit::Microseconds.format(SENSOR_TIME_END_EXCLUSIVE_MAX),
            "18446744073709551616 µs"
        );
        assert_eq!(
            ReplayTimeUnit::Seconds.format(SENSOR_TIME_END_EXCLUSIVE_MAX),
            "18446744073709.551616 s"
        );
    }

    #[gpui::test]
    async fn mounted_time_unit_choices_work_with_pointer_and_keyboard_without_seeking(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            cx.notify();
        });
        window_cx.simulate_resize(gpui::size(px(1024.), px(768.)));
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let track = window_cx.debug_bounds("replay-timeline-track").unwrap();
        for unit in ReplayTimeUnit::ALL {
            panel.update(window_cx, |panel, cx| {
                if !panel.time_unit_menu_open {
                    panel.activate(PanelAction::ToggleTimeUnitMenu, cx);
                }
            });
            window_cx.update(|window, app| window.draw(app).clear(app));
            window_cx.run_until_parked();
            let bounds = window_cx.debug_bounds(unit.element_id()).unwrap();
            assert!(bounds.bottom() <= px(768.));
            window_cx.simulate_mouse_move(bounds.center(), None, gpui::Modifiers::default());
            window_cx.simulate_mouse_down(
                bounds.center(),
                MouseButton::Left,
                gpui::Modifiers::default(),
            );
            window_cx.simulate_mouse_up(
                bounds.center(),
                MouseButton::Left,
                gpui::Modifiers::default(),
            );
            window_cx.update(|window, app| window.draw(app).clear(app));
            panel.read_with(window_cx, |panel, _| {
                assert_eq!(panel.time_unit, unit);
                assert!(!panel.time_unit_menu_open);
                assert_eq!(
                    panel
                        .controller
                        .snapshot()
                        .unwrap()
                        .timeline
                        .sensor_time_range,
                    snapshot().timeline.sensor_time_range
                );
                assert_eq!(panel.controller.snapshot().unwrap().timeline.cursor_us, 200);
                assert!(panel.controller.pending_request().is_none());
            });
            assert_eq!(window_cx.debug_bounds("replay-timeline-track"), Some(track));
        }
        panel.update(window_cx, |panel, cx| {
            panel.activate(PanelAction::ToggleTimeUnitMenu, cx);
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        let focus = panel.read_with(window_cx, |panel, _| panel.time_unit_focus[1].clone());
        window_cx.update(|window, app| focus.focus(window, app));
        press_and_release_keys(window_cx, "enter");
        panel.read_with(window_cx, |panel, _| {
            assert_eq!(panel.time_unit, ReplayTimeUnit::Seconds)
        });
        panel.update(window_cx, |panel, cx| {
            panel.activate(PanelAction::ToggleTimeUnitMenu, cx);
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        let focus = panel.read_with(window_cx, |panel, _| panel.time_unit_focus[2].clone());
        window_cx.update(|window, app| focus.focus(window, app));
        press_and_release_keys(window_cx, "space");
        panel.read_with(window_cx, |panel, _| {
            assert_eq!(panel.time_unit, ReplayTimeUnit::Milliseconds)
        });
    }

    #[gpui::test]
    async fn mounted_controls_stay_in_place_across_pending_playback_and_error_states(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        for width in [640., 756., 1024., 1440.] {
            window_cx.simulate_resize(gpui::size(px(width), px(768.)));
            panel.update(window_cx, |panel, cx| {
                panel.controller = controller();
                panel.message = None;
                panel.secondary_tools_open = true;
                panel.filter_drawer_explicit = true;
                panel.filter_drawer_open = true;
                cx.notify();
            });
            window_cx.update(|window, app| window.draw(app).clear(app));
            window_cx.run_until_parked();
            let ids = [
                "replay-step-back",
                "replay-play-pause",
                "replay-step-forward",
                "replay-timeline-track",
                "replay-filter-apply",
                "replay-filter-reset",
                "replay-filter-bypass",
            ];
            let baseline = ids.map(|id| window_cx.debug_bounds(id).unwrap());
            for state in 0..4 {
                panel.update(window_cx, |panel, cx| match state {
                    0 => panel.activate(PanelAction::TogglePlayback, cx),
                    1 => {
                        let request = dispatched_request(&mut panel.controller);
                        let mut playing = snapshot();
                        playing.timeline.playing = true;
                        panel.receive_result(
                            ReplayAnalysisResult {
                                generation: request.generation,
                                request_id: request.request_id,
                                outcome: ReplayAnalysisOutcome::Applied {
                                    snapshot: playing,
                                    temporal_state_reset: false,
                                },
                            },
                            cx,
                        );
                    }
                    2 => panel.activate(
                        PanelAction::SelectExportMode(ClipExportMode::FilteredDerived),
                        cx,
                    ),
                    _ => {
                        panel.message = Some(
                            "The replay request could not be applied. Try the action again."
                                .repeat(8),
                        );
                        cx.notify();
                    }
                });
                window_cx.update(|window, app| window.draw(app).clear(app));
                window_cx.run_until_parked();
                for (id, expected) in ids.into_iter().zip(baseline) {
                    assert_eq!(
                        window_cx.debug_bounds(id),
                        Some(expected),
                        "{id} moved at width {width}, state {state}"
                    );
                }
            }
            panel.update(window_cx, |panel, cx| {
                let timeline = &mut panel.controller.connected.as_mut().unwrap().1.timeline;
                timeline.cursor_us = timeline.sensor_time_range.end_us_inclusive;
                timeline.previous_step_target_us = Some(timeline.cursor_us - 1);
                timeline.next_step_target_us = None;
                panel.message = None;
                cx.notify();
            });
            window_cx.update(|window, app| window.draw(app).clear(app));
            window_cx.run_until_parked();
            assert_eq!(
                window_cx.debug_bounds("replay-play-pause"),
                Some(baseline[1]),
                "Play Again keeps the primary control width at width {width}"
            );
            assert!(window_cx.debug_bounds("replay-current-time").is_some());
            assert!(window_cx.debug_bounds("replay-duration").is_some());
        }
    }

    #[test]
    fn nonzero_recording_origin_uses_the_same_duration_for_labels_targets_and_selection() {
        let bounds = SensorTimeBounds::new(1_708_000, 66_451_259).unwrap();
        assert_eq!(bounds.span_us(), 64_743_259);
        assert_eq!(format_relative_time(bounds.span_us()), "01:04.743");
        for (fraction, sensor_time_us) in [
            (0.0, 1_708_000),
            (0.25, 17_893_815),
            (0.5, 34_079_630),
            (0.75, 50_265_444),
            (1.0, 66_451_259),
        ] {
            assert_eq!(
                bounds.sensor_time_at_fraction(fraction).unwrap(),
                sensor_time_us
            );
            assert!(
                (bounds.fraction_at(u128::from(sensor_time_us)) - f64::from(fraction)).abs()
                    <= 1.0 / bounds.span_us() as f64
            );
        }
        assert_eq!(bounds.elapsed_us(bounds.start_us), 0);
        assert_eq!(bounds.elapsed_us(bounds.end_us_inclusive), bounds.span_us());
        let selection = bounds.as_exclusive_range();
        assert_eq!(selection.start_us, 1_708_000);
        assert_eq!(selection.end_us_exclusive, 66_451_260);
        assert!(selection.contains(bounds.end_us_inclusive));
        assert_eq!(bounds.fraction_at(selection.end_us_exclusive), 1.0);
        assert!(bounds.sensor_time_at_fraction(f32::NAN).is_err());
    }

    #[test]
    fn filter_contract_validates_half_open_ranges_geometry_order_and_bounds() {
        let bounds = SensorTimeRange::new(100, 301).unwrap();
        let geometry = SensorGeometry {
            width: 1280,
            height: 720,
        };
        let mut chain = ReplayFilterChain {
            filters: vec![
                ReplayFilterSpec::TemporalRange(TemporalRangeFilter {
                    start_us: 120,
                    end_us_exclusive: 300,
                }),
                ReplayFilterSpec::SpatialRoi(SpatialROIFilter {
                    x_min: 1,
                    y_min: 1,
                    x_max_exclusive: 1280,
                    y_max_exclusive: 720,
                }),
                ReplayFilterSpec::Polarity(PolarityFilter {
                    include_on: true,
                    include_off: false,
                }),
                ReplayFilterSpec::PerPixelRefractory(PerPixelRefractoryFilter {
                    refractory_us: 25,
                }),
                ReplayFilterSpec::SpatiotemporalNeighbor(SpatiotemporalNeighborFilter {
                    time_window_us: 30,
                    radius_px: 4,
                    min_neighbors: 80,
                }),
            ],
        };
        assert!(chain.validate(bounds, geometry).is_ok());
        assert!(chain.kind_order().len() == MAX_FILTER_COUNT);
        {
            let ReplayFilterSpec::TemporalRange(temporal) = &mut chain.filters[0] else {
                panic!("temporal filter order changed")
            };
            temporal.end_us_exclusive = 302;
        }
        assert!(chain.validate(bounds, geometry).is_err());
        {
            let ReplayFilterSpec::TemporalRange(temporal) = &mut chain.filters[0] else {
                panic!("temporal filter order changed")
            };
            temporal.end_us_exclusive = 300;
        }
        {
            let ReplayFilterSpec::SpatialRoi(roi) = &mut chain.filters[1] else {
                panic!("ROI filter order changed")
            };
            roi.x_max_exclusive = 1281;
        }
        assert!(chain.validate(bounds, geometry).is_err());
        {
            let ReplayFilterSpec::SpatialRoi(roi) = &mut chain.filters[1] else {
                panic!("ROI filter order changed")
            };
            roi.x_max_exclusive = 1280;
        }
        chain.filters.push(chain.filters[2].clone());
        assert!(chain.validate(bounds, geometry).is_err());
        assert!(
            ReplayFilterChain {
                filters: vec![ReplayFilterSpec::SpatiotemporalNeighbor(
                    SpatiotemporalNeighborFilter {
                        time_window_us: 1,
                        radius_px: MAX_NEIGHBOR_RADIUS + 1,
                        min_neighbors: 1,
                    }
                )],
            }
            .validate(bounds, geometry)
            .is_err()
        );
        assert!(
            ReplayFilterChain {
                filters: vec![ReplayFilterSpec::PerPixelRefractory(
                    PerPixelRefractoryFilter { refractory_us: 1 }
                )],
            }
            .validate(
                bounds,
                SensorGeometry {
                    width: 2049,
                    height: 1024
                }
            )
            .is_err()
        );
    }

    #[test]
    fn combined_temporal_filters_respect_the_actual_state_budget() {
        let bounds = SensorTimeRange::new(100, 301).unwrap();
        let refractory =
            ReplayFilterSpec::PerPixelRefractory(PerPixelRefractoryFilter { refractory_us: 25 });
        let neighbor = ReplayFilterSpec::SpatiotemporalNeighbor(SpatiotemporalNeighborFilter {
            time_window_us: 30,
            radius_px: 1,
            min_neighbors: 1,
        });
        let large = SensorGeometry {
            width: 2048,
            height: 1024,
        };
        for filter in [&refractory, &neighbor] {
            ReplayFilterChain {
                filters: vec![filter.clone()],
            }
            .validate(bounds, large)
            .unwrap();
        }
        let combined = ReplayFilterChain {
            filters: vec![refractory, neighbor],
        };
        for height in [911, 1024] {
            assert!(
                combined
                    .validate(
                        bounds,
                        SensorGeometry {
                            width: 2048,
                            height
                        }
                    )
                    .unwrap_err()
                    .to_string()
                    .contains("published budget")
            );
        }
        combined
            .validate(
                bounds,
                SensorGeometry {
                    width: 2048,
                    height: 910,
                },
            )
            .unwrap();
    }

    #[test]
    fn drag_seeks_each_latest_target_after_the_matching_preview_paint() {
        let mut controller = controller();
        controller.begin_scrub().unwrap();
        controller.update_scrub(140).unwrap();
        let first = dispatched_request(&mut controller);
        assert_eq!(
            first.operation,
            ReplayOperation::Seek {
                sensor_time_us: 140,
                reset_temporal_state: true,
            }
        );
        controller.update_scrub(188).unwrap();
        controller.update_scrub(260).unwrap();
        assert_eq!(controller.scrub_target_us(), Some(260));
        assert!(controller.take_requests().is_empty());
        assert_eq!(controller.release_scrub().unwrap(), Some(first.request_id));

        let mut first_snapshot = snapshot();
        first_snapshot.timeline.cursor_us = 140;
        first_snapshot.timeline.previous_step_target_us = Some(120);
        first_snapshot.timeline.next_step_target_us = Some(160);
        assert!(first_snapshot.validate().is_ok());
        assert!(applied(&mut controller, &first, first_snapshot));
        assert!(controller.preview_frame_painted(1, 140));
        assert!(controller.last_scrub_paint_latency().is_some());
        let second = dispatched_request(&mut controller);
        assert_eq!(
            second.operation,
            ReplayOperation::Seek {
                sensor_time_us: 260,
                reset_temporal_state: true,
            }
        );

        let mut final_snapshot = snapshot();
        final_snapshot.timeline.cursor_us = 260;
        final_snapshot.timeline.previous_step_target_us = Some(240);
        final_snapshot.timeline.next_step_target_us = Some(280);
        assert!(final_snapshot.validate().is_ok());
        assert!(applied(&mut controller, &second, final_snapshot));
        assert!(controller.preview_frame_painted(2, 260));
        assert_eq!(controller.snapshot().unwrap().timeline.cursor_us, 260);
        assert_eq!(controller.scrub_target_us(), None);
        assert!(controller.pending_request().is_none());
    }

    #[test]
    fn drag_matches_painted_frames_in_both_result_orders_without_accepting_old_frames() {
        for paint_before_result in [false, true] {
            let mut controller = controller();
            assert!(!controller.preview_frame_painted(10, 200));
            controller.begin_scrub().unwrap();
            controller.update_scrub(140).unwrap();
            let first = dispatched_request(&mut controller);
            controller.update_scrub(260).unwrap();
            assert!(!controller.preview_frame_painted(11, 200));
            if paint_before_result {
                assert!(!controller.preview_frame_painted(12, 140));
            }
            let mut first_snapshot = snapshot();
            first_snapshot.timeline.cursor_us = 140;
            first_snapshot.timeline.previous_step_target_us = Some(120);
            first_snapshot.timeline.next_step_target_us = Some(160);
            assert!(first_snapshot.validate().is_ok());
            assert!(controller.receive_result_with_preview(
                ReplayAnalysisResult {
                    generation: first.generation,
                    request_id: first.request_id,
                    outcome: ReplayAnalysisOutcome::Applied {
                        snapshot: first_snapshot,
                        temporal_state_reset: true,
                    },
                },
                Some(12),
            ));
            if !paint_before_result {
                assert!(matches!(
                    controller
                        .pending_request()
                        .map(|request| &request.operation),
                    Some(ReplayOperation::Seek {
                        sensor_time_us: 260,
                        ..
                    })
                ));
                assert!(!controller.preview_frame_painted(11, 200));
                assert!(controller.preview_frame_painted(12, 140));
            }
            assert_eq!(controller.scrub_target_us(), Some(260));
            assert!(controller.last_scrub_paint_latency().is_some());
            assert!(!controller.preview_frame_painted(12, 140));
            let next = dispatched_request(&mut controller);
            assert_eq!(
                next.operation,
                ReplayOperation::Seek {
                    sensor_time_us: 260,
                    reset_temporal_state: true,
                }
            );
            assert!(matches!(controller.scrub, ScrubState::Dragging(_)));
        }
    }

    #[test]
    fn cancelling_a_playing_drag_restores_position_and_playback_after_paint() {
        let mut controller = controller();
        controller.connected.as_mut().unwrap().1.timeline.playing = true;
        controller.begin_scrub().unwrap();
        controller.update_scrub(260).unwrap();
        let pause = dispatched_request(&mut controller);
        assert_eq!(
            pause.operation,
            ReplayOperation::SetPlayback { playing: false }
        );
        let mut paused_snapshot = snapshot();
        paused_snapshot.timeline.playing = false;
        assert!(applied(&mut controller, &pause, paused_snapshot));

        let queued_seek = controller.pending_request().unwrap().clone();
        assert_eq!(
            queued_seek.operation,
            ReplayOperation::Seek {
                sensor_time_us: 260,
                reset_temporal_state: true,
            }
        );
        assert_eq!(
            controller.cancel_scrub().unwrap(),
            Some(queued_seek.request_id)
        );
        let seek = dispatched_request(&mut controller);
        assert_eq!(
            seek.operation,
            ReplayOperation::Seek {
                sensor_time_us: 200,
                reset_temporal_state: true,
            }
        );
        let mut restored_snapshot = snapshot();
        restored_snapshot.timeline.playing = false;
        assert!(applied(&mut controller, &seek, restored_snapshot));
        assert!(controller.preview_frame_painted(1, 200));

        let resume = dispatched_request(&mut controller);
        assert_eq!(
            resume.operation,
            ReplayOperation::SetPlayback { playing: true }
        );
        let mut resumed_snapshot = snapshot();
        resumed_snapshot.timeline.playing = true;
        assert!(applied(&mut controller, &resume, resumed_snapshot));
        assert_eq!(controller.scrub_target_us(), None);
        assert!(controller.snapshot().unwrap().timeline.playing);
    }

    #[test]
    fn invalid_scrub_range_does_not_replace_the_last_valid_drag_position() {
        let mut controller = controller();
        controller.begin_scrub().unwrap();
        controller.update_scrub(150).unwrap();
        assert!(controller.update_scrub(301).is_err());
        let request_id = controller.release_scrub().unwrap().unwrap();
        let request = dispatched_request(&mut controller);
        assert_eq!(request.request_id, request_id);
        assert_eq!(
            request.operation,
            ReplayOperation::Seek {
                sensor_time_us: 150,
                reset_temporal_state: true,
            }
        );
    }

    #[test]
    fn backward_step_is_a_temporal_state_resetting_seek_and_ack_is_authoritative() {
        let mut controller = controller();
        let request_id = controller.request_step_backward().unwrap();
        let request = dispatched_request(&mut controller);
        assert_eq!(request.request_id, request_id);
        assert_eq!(
            request.operation,
            ReplayOperation::StepBackward {
                from_sensor_time_us: 200,
                to_sensor_time_us: 180,
                reset_temporal_state: true,
            }
        );
        assert_eq!(controller.snapshot().unwrap().timeline.cursor_us, 200);
        let mut response = snapshot();
        response.timeline.cursor_us = 180;
        response.timeline.previous_step_target_us = Some(160);
        response.timeline.next_step_target_us = Some(200);
        assert!(applied(&mut controller, &request, response));
        assert_eq!(controller.snapshot().unwrap().timeline.cursor_us, 180);
    }

    #[test]
    fn playing_step_waits_for_pause_ack_and_uses_updated_cursor_and_neighbor() {
        for forward in [false, true] {
            let mut controller = controller();
            let mut playing = snapshot();
            playing.timeline.playing = true;
            controller
                .accept_timeline(ReplaySessionGeneration(3), playing)
                .unwrap();
            let pause_id = if forward {
                controller.request_step_forward().unwrap()
            } else {
                controller.request_step_backward().unwrap()
            };
            let pause = dispatched_request(&mut controller);
            assert_eq!(pause.request_id, pause_id);
            assert_eq!(
                pause.operation,
                ReplayOperation::SetPlayback { playing: false }
            );
            let mut paused = snapshot();
            paused.timeline.cursor_us = 240;
            paused.timeline.previous_step_target_us = Some(220);
            paused.timeline.next_step_target_us = Some(260);
            assert!(applied(&mut controller, &pause, paused));
            let step = dispatched_request(&mut controller);
            assert_eq!(
                step.operation,
                if forward {
                    ReplayOperation::StepForward {
                        from_sensor_time_us: 240,
                        to_sensor_time_us: 260,
                        reset_temporal_state: true,
                    }
                } else {
                    ReplayOperation::StepBackward {
                        from_sensor_time_us: 240,
                        to_sensor_time_us: 220,
                        reset_temporal_state: true,
                    }
                }
            );
            let mut stepped = snapshot();
            stepped.timeline.cursor_us = if forward { 260 } else { 220 };
            stepped.timeline.previous_step_target_us = Some(200);
            stepped.timeline.next_step_target_us = Some(280);
            assert!(applied(&mut controller, &step, stepped));
            assert!(!controller.snapshot().unwrap().timeline.playing);
            assert!(controller.pending_request().is_none());
        }
    }

    #[test]
    fn play_and_pause_are_acknowledged_timeline_requests() {
        let mut controller = controller();
        for playing in [true, false] {
            let request_id = controller.request_playback(playing).unwrap();
            let request = dispatched_request(&mut controller);
            assert_eq!(request.request_id, request_id);
            assert_eq!(request.operation, ReplayOperation::SetPlayback { playing });
            let mut response = controller.snapshot().unwrap().clone();
            response.timeline.playing = playing;
            assert!(applied(&mut controller, &request, response));
            assert_eq!(controller.snapshot().unwrap().timeline.playing, playing);
        }
    }

    #[test]
    fn playback_rate_is_typed_validated_and_acknowledged() {
        let mut controller = controller();
        let request_id = controller.request_rate(0.5).unwrap();
        let request = dispatched_request(&mut controller);
        assert_eq!(request.request_id, request_id);
        assert_eq!(request.operation, ReplayOperation::SetRate { rate: 0.5 });
        let mut response = controller.snapshot().unwrap().clone();
        response.timeline.rate = 0.5;
        assert!(applied(&mut controller, &request, response));
        assert_eq!(controller.snapshot().unwrap().timeline.rate, 0.5);
        assert_eq!(ReplayRate::step(0.5, false), Some(ReplayRate::Quarter));
        assert_eq!(ReplayRate::step(0.5, true), Some(ReplayRate::Normal));
        assert_eq!(ReplayRate::step(0.1, false), None);
        assert_eq!(ReplayRate::step(2.0, true), None);
        for rate in [0.0, -0.1, 2.5, f64::NAN, f64::INFINITY] {
            assert!(
                controller.request_rate(rate).is_err(),
                "accepted invalid playback rate {rate}"
            );
        }
    }

    #[gpui::test]
    async fn mounted_speed_buttons_are_compact_and_keyboard_steppable(cx: &mut TestAppContext) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        window_cx.simulate_resize(gpui::size(px(640.), px(480.)));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let menu = window_cx.debug_bounds("replay-speed-menu").unwrap();
        assert!(menu.size.width <= px(72.));
        window_cx.simulate_mouse_move(menu.center(), None, gpui::Modifiers::default());
        window_cx.simulate_mouse_down(menu.center(), MouseButton::Left, gpui::Modifiers::default());
        window_cx.simulate_mouse_up(menu.center(), MouseButton::Left, gpui::Modifiers::default());
        window_cx.update(|window, app| window.draw(app).clear(app));
        let mut buttons = Vec::new();
        for rate in ReplayRate::ALL {
            let bounds = window_cx.debug_bounds(rate.element_id()).unwrap();
            assert!(bounds.size.width <= px(64.));
            assert!(bounds.size.height <= px(40.));
            assert!(bounds.bottom() <= px(480.));
            buttons.push(bounds.center());
        }
        let half = window_cx.debug_bounds("replay-speed-0-5").unwrap();
        window_cx.simulate_mouse_move(half.center(), None, gpui::Modifiers::default());
        window_cx.simulate_mouse_down(half.center(), MouseButton::Left, gpui::Modifiers::default());
        window_cx.simulate_mouse_up(half.center(), MouseButton::Left, gpui::Modifiers::default());
        panel.read_with(window_cx, |panel, _| {
            assert_eq!(
                panel
                    .controller
                    .pending_request()
                    .map(|request| request.operation.clone()),
                Some(ReplayOperation::SetRate { rate: 0.5 })
            );
        });
        panel.update(window_cx, |panel, cx| {
            let request = dispatched_request(&mut panel.controller);
            let mut response = snapshot();
            response.timeline.rate = 0.5;
            assert!(panel.receive_result(
                ReplayAnalysisResult {
                    generation: request.generation,
                    request_id: request.request_id,
                    outcome: ReplayAnalysisOutcome::Applied {
                        snapshot: response,
                        temporal_state_reset: false,
                    },
                },
                cx,
            ));
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        let focus = panel.read_with(window_cx, |panel, _| panel.focus_handle.clone());
        window_cx.update(|window, app| focus.focus(window, app));
        window_cx.simulate_keystrokes("<");
        panel.read_with(window_cx, |panel, _| {
            assert_eq!(
                panel
                    .controller
                    .pending_request()
                    .map(|request| request.operation.clone()),
                Some(ReplayOperation::SetRate { rate: 0.25 })
            );
        });
        assert_eq!(buttons.len(), ReplayRate::ALL.len());
    }

    #[test]
    fn playback_filter_draft_order_reset_and_bypass_are_typed_requests() {
        let mut controller = controller();
        assert!(
            controller
                .add_filter(ReplayFilterKind::TemporalRange)
                .is_ok()
        );
        assert!(controller.add_filter(ReplayFilterKind::Polarity).is_ok());
        controller.move_filter(1, true).unwrap();
        controller.toggle_polarity(0, true).unwrap();
        assert!(controller.filters_dirty());
        let apply_id = controller.request_apply_filters().unwrap();
        let apply = dispatched_request(&mut controller);
        assert_eq!(apply.request_id, apply_id);
        let ReplayOperation::SetFilters {
            filters,
            preserve_original_events,
            reset_temporal_state,
        } = &apply.operation
        else {
            panic!("filter edit was not typed as SetFilters")
        };
        assert!(*preserve_original_events);
        assert!(*reset_temporal_state);
        assert_eq!(
            filters.kind_order(),
            vec![ReplayFilterKind::Polarity, ReplayFilterKind::TemporalRange]
        );
        let mut response = snapshot();
        response.filters = filters.clone();
        assert!(applied(&mut controller, &apply, response));
        assert!(!controller.filters_dirty());
        assert!(controller.request_set_bypass(true).is_ok());
        let bypass = dispatched_request(&mut controller);
        assert_eq!(
            bypass.operation,
            ReplayOperation::SetBypass {
                bypassed: true,
                preserve_original_events: true,
                reset_temporal_state: true,
            }
        );
        let mut response = controller.snapshot().unwrap().clone();
        response.filters_bypassed = true;
        assert!(applied(&mut controller, &bypass, response));
        assert!(controller.request_reset_filters().is_ok());
        let reset = dispatched_request(&mut controller);
        assert_eq!(
            reset.operation,
            ReplayOperation::ResetFilters {
                preserve_original_events: true,
                reset_temporal_state: true,
            }
        );
        let mut response = snapshot();
        response.filters_bypassed = true;
        assert!(applied(&mut controller, &reset, response));
        assert_eq!(
            controller.snapshot().unwrap().timeline.source_path,
            PathBuf::from("/recordings/source.mcap")
        );
        assert!(controller.snapshot().unwrap().filters.filters.is_empty());
    }

    #[test]
    fn rejected_and_stale_generation_or_request_results_never_overwrite_state() {
        let mut controller = controller();
        let id = controller.request_seek(220).unwrap();
        let request = dispatched_request(&mut controller);
        let prior = controller.snapshot().unwrap().clone();
        assert!(!controller.receive_result(ReplayAnalysisResult {
            generation: ReplaySessionGeneration(2),
            request_id: id,
            outcome: ReplayAnalysisOutcome::Rejected("old source".into()),
        }));
        assert!(!controller.receive_result(ReplayAnalysisResult {
            generation: request.generation,
            request_id: ReplayRequestId(id.0 + 1),
            outcome: ReplayAnalysisOutcome::Rejected("wrong request".into()),
        }));
        assert_eq!(controller.snapshot(), Some(&prior));
        assert!(controller.receive_result(ReplayAnalysisResult {
            generation: request.generation,
            request_id: id,
            outcome: ReplayAnalysisOutcome::Rejected("seek refused".into()),
        }));
        assert_eq!(controller.snapshot(), Some(&prior));
        assert!(controller.last_message().unwrap().contains("seek refused"));
        assert!(
            !controller
                .accept_timeline(ReplaySessionGeneration(2), snapshot())
                .unwrap()
        );
    }

    #[test]
    fn generation_change_clears_pending_requests_and_rejects_old_results() {
        let mut controller = controller();
        let id = controller.request_playback(true).unwrap();
        let old = dispatched_request(&mut controller);
        assert!(
            controller
                .accept_timeline(ReplaySessionGeneration(4), snapshot())
                .unwrap()
        );
        assert!(controller.pending_request().is_none());
        assert!(!controller.receive_result(ReplayAnalysisResult {
            generation: old.generation,
            request_id: id,
            outcome: ReplayAnalysisOutcome::Rejected("stale".into()),
        }));
        assert_eq!(controller.gate(), ReplayTransportGate::Connected);
    }

    #[test]
    fn export_pending_success_and_error_keep_original_and_derived_distinct() {
        let mut controller = controller();
        controller
            .request_set_range(SensorTimeRange::new(130, 190).unwrap())
            .unwrap();
        let range_request = dispatched_request(&mut controller);
        let mut response = snapshot();
        response.timeline.playback =
            PlaybackSelection::Committed(SensorTimeRange::new(130, 190).unwrap());
        assert!(applied(&mut controller, &range_request, response));
        controller.add_filter(ReplayFilterKind::Polarity).unwrap();
        let filters_id = controller.request_apply_filters().unwrap();
        let filters_request = dispatched_request(&mut controller);
        assert_eq!(filters_request.request_id, filters_id);
        let mut filtered_snapshot = snapshot();
        filtered_snapshot.timeline.playback =
            PlaybackSelection::Committed(SensorTimeRange::new(130, 190).unwrap());
        filtered_snapshot.filters = controller.draft_filters().unwrap().clone();
        assert!(applied(
            &mut controller,
            &filters_request,
            filtered_snapshot
        ));
        let original_id = controller
            .request_export_clip(ClipExportMode::OriginalEvents)
            .unwrap();
        let original = dispatched_request(&mut controller);
        assert_eq!(original.request_id, original_id);
        assert_eq!(
            controller.pending_dispatch_state(),
            Some("Applying replay change")
        );
        let ReplayOperation::ExportClip {
            range,
            mode,
            filter_specs,
            output_path,
            source_generation,
        } = &original.operation
        else {
            panic!("clip export was not represented by the typed producer request")
        };
        assert_eq!(*range, SensorTimeRange::new(130, 190).unwrap());
        assert_eq!(*mode, ClipExportMode::OriginalEvents);
        assert!(filter_specs.filters.is_empty());
        assert_eq!(
            output_path.parent(),
            Some(PathBuf::from("/exports").as_path())
        );
        assert_eq!(*source_generation, ReplaySessionGeneration(3));
        assert!(controller.receive_result(ReplayAnalysisResult {
            generation: original.generation,
            request_id: original.request_id,
            outcome: ReplayAnalysisOutcome::Exported(clip_receipt(&original, "[]")),
        }));
        assert!(
            controller
                .last_message()
                .unwrap()
                .contains("Exported Original events")
        );
        let derived_id = controller
            .request_export_clip(ClipExportMode::FilteredDerived)
            .unwrap();
        let derived = dispatched_request(&mut controller);
        assert_eq!(derived.request_id, derived_id);
        assert!(controller.receive_result(ReplayAnalysisResult {
            generation: derived.generation,
            request_id: derived.request_id,
            outcome: ReplayAnalysisOutcome::ExportFailed("writer rejected the clip".into()),
        }));
        assert!(
            controller
                .last_message()
                .unwrap()
                .contains("Filtered derived clip export failed")
        );
        let original = controller.snapshot().unwrap().timeline.source_path.clone();
        assert_eq!(original, PathBuf::from("/recordings/source.mcap"));
    }

    #[test]
    fn clip_progress_and_cancel_are_correlated_to_the_pending_export() {
        let mut controller = controller();
        let range = SensorTimeRange::new(130, 190).unwrap();
        controller.request_set_range(range).unwrap();
        let range_request = dispatched_request(&mut controller);
        let mut selected_snapshot = snapshot();
        selected_snapshot.timeline.playback =
            PlaybackSelection::Committed(SensorTimeRange::new(130, 190).unwrap());
        assert!(applied(&mut controller, &range_request, selected_snapshot));
        let export_id = controller
            .request_export_clip(ClipExportMode::OriginalEvents)
            .unwrap();
        let export = dispatched_request(&mut controller);
        let progress = ClipExportProgress {
            input_events: 20,
            input_triggers: 4,
            selected_events: 16,
            selected_triggers: 3,
            decoded_sensor_bytes: 1024,
            output_payload_bytes: 768,
        };
        assert!(controller.receive_progress(ReplayAnalysisProgressEvent {
            generation: export.generation,
            request_id: export_id,
            progress: progress.clone(),
        }));
        assert_eq!(controller.export_progress(), Some(&progress));
        assert!(controller.can_cancel_export());
        controller.request_cancel_export().unwrap();
        assert!(controller.export_cancel_requested());
        assert_eq!(
            controller.take_export_cancel_requests(),
            vec![ReplayExportCancelRequest {
                generation: export.generation,
                export_request_id: export_id,
            }]
        );
        assert!(!controller.receive_progress(ReplayAnalysisProgressEvent {
            generation: export.generation,
            request_id: ReplayRequestId(export_id.0 + 1),
            progress: progress.clone(),
        }));
        let regressive = ClipExportProgress {
            input_events: 19,
            ..progress
        };
        assert!(!controller.receive_progress(ReplayAnalysisProgressEvent {
            generation: export.generation,
            request_id: export_id,
            progress: regressive,
        }));
        assert!(controller.receive_result(ReplayAnalysisResult {
            generation: export.generation,
            request_id: export_id,
            outcome: ReplayAnalysisOutcome::ExportCancelled("cancel acknowledged".into()),
        }));
        assert!(controller.pending_request().is_none());
        assert!(!controller.export_cancel_requested());
        assert!(
            controller
                .last_message()
                .unwrap()
                .contains("clip export was cancelled")
        );
    }

    #[test]
    fn export_rejects_invalid_ranges_and_receipts_that_target_the_source() {
        let mut controller = controller();
        assert_eq!(
            controller.request_export_clip(ClipExportMode::OriginalEvents),
            Err(ReplayControllerError::NoSelection)
        );
        controller
            .request_set_range(SensorTimeRange::new(130, 190).unwrap())
            .unwrap();
        let range_request = dispatched_request(&mut controller);
        let mut response = snapshot();
        response.timeline.playback =
            PlaybackSelection::Committed(SensorTimeRange::new(130, 190).unwrap());
        assert!(applied(&mut controller, &range_request, response));
        controller
            .request_export_clip(ClipExportMode::OriginalEvents)
            .unwrap();
        let request = dispatched_request(&mut controller);
        let mut receipt = clip_receipt(&request, "[]");
        receipt.output_path = request.input_path.clone();
        assert!(controller.receive_result(ReplayAnalysisResult {
            generation: request.generation,
            request_id: request.request_id,
            outcome: ReplayAnalysisOutcome::Exported(receipt),
        }));
        assert!(
            controller
                .last_message()
                .unwrap()
                .contains("export result does not match the selected clip")
        );
    }

    #[test]
    fn live_source_session_and_recording_context_lock_every_request() {
        let mut controller = controller();
        controller.set_host_context(ReplayHostContext {
            source: Source::Camera,
            live_session_active: true,
            live_recording_active: true,
            replay_session_active: false,
            source_generation: None,
            replay_analysis_error: None,
            replay_completed: false,
            export_directory: PathBuf::from("/exports"),
            recording_active: false,
        });
        assert_eq!(controller.gate(), ReplayTransportGate::ReplayOnly);
        assert_eq!(
            controller.request_seek(180),
            Err(ReplayControllerError::ReplayOnly)
        );
        assert!(controller.snapshot().is_none());
        controller.set_host_context(ReplayHostContext {
            source: Source::Replay,
            live_session_active: true,
            live_recording_active: false,
            replay_session_active: true,
            source_generation: Some(1),
            replay_analysis_error: None,
            replay_completed: false,
            export_directory: PathBuf::from("/exports"),
            recording_active: false,
        });
        assert_eq!(controller.gate(), ReplayTransportGate::LiveSession);
        assert_eq!(
            controller.request_playback(true),
            Err(ReplayControllerError::LiveSessionLocked)
        );
        controller.set_host_context(ReplayHostContext {
            source: Source::Replay,
            live_session_active: false,
            live_recording_active: true,
            replay_session_active: true,
            source_generation: Some(1),
            replay_analysis_error: None,
            replay_completed: false,
            export_directory: PathBuf::from("/exports"),
            recording_active: false,
        });
        assert_eq!(controller.gate(), ReplayTransportGate::LiveRecording);
        assert_eq!(
            controller.request_step_backward(),
            Err(ReplayControllerError::LiveRecordingLocked)
        );
    }

    #[test]
    fn replay_session_source_generation_tears_down_stale_connection_and_results() {
        let mut controller = controller();
        let request_id = controller.request_playback(true).unwrap();
        let stale_request = dispatched_request(&mut controller);
        controller.set_host_context(ReplayHostContext {
            source: Source::Replay,
            live_session_active: false,
            live_recording_active: false,
            replay_session_active: true,
            source_generation: Some(2),
            replay_analysis_error: None,
            replay_completed: false,
            export_directory: PathBuf::from("/exports"),
            recording_active: false,
        });
        assert_eq!(controller.gate(), ReplayTransportGate::Connecting);
        assert!(controller.snapshot().is_none());
        assert!(controller.pending_request().is_none());
        assert!(!controller.receive_result(ReplayAnalysisResult {
            generation: stale_request.generation,
            request_id,
            outcome: ReplayAnalysisOutcome::Rejected("old source response".into()),
        }));
        assert!(
            !controller
                .accept_timeline_for_source(1, ReplaySessionGeneration(4), snapshot())
                .unwrap()
        );
        assert!(
            controller
                .accept_timeline_for_source(2, ReplaySessionGeneration(4), snapshot())
                .unwrap()
        );
        assert_eq!(controller.gate(), ReplayTransportGate::Connected);
        controller.set_host_context(ReplayHostContext {
            source: Source::Replay,
            live_session_active: false,
            live_recording_active: false,
            replay_session_active: false,
            source_generation: Some(2),
            replay_analysis_error: None,
            replay_completed: false,
            export_directory: PathBuf::from("/exports"),
            recording_active: false,
        });
        assert_eq!(controller.gate(), ReplayTransportGate::Inactive);
        assert!(controller.snapshot().is_none());
        assert!(controller.last_message().is_none());
    }

    #[test]
    fn rejection_counts_reconcile_per_filter_in_order_and_total() {
        let mut snapshot = snapshot();
        snapshot.filters = ReplayFilterChain {
            filters: vec![ReplayFilterSpec::Polarity(PolarityFilter {
                include_on: true,
                include_off: false,
            })],
        };
        snapshot.filter_counts = Some(ReplayFilterCounts {
            input_count: 10,
            retained_count: 6,
            rejected_count: 4,
            stages: vec![ReplayFilterStageCounts {
                filter: ReplayFilterKind::Polarity,
                input_count: 10,
                retained_count: 6,
                rejected_count: 4,
            }],
        });
        assert!(snapshot.validate().is_ok());
        snapshot.filter_counts.as_mut().unwrap().stages[0].rejected_count = 3;
        assert!(snapshot.validate().is_err());
    }

    #[test]
    fn timeline_geometry_clamps_window_coordinates_and_rejects_unlaid_out_tracks() {
        let geometry = TimelineTrackGeometry {
            left: 412.0,
            width: 250.0,
        };
        assert_eq!(geometry.fraction(412.0).unwrap(), 0.0);
        assert_eq!(geometry.fraction(537.0).unwrap(), 0.5);
        assert_eq!(geometry.fraction(662.0).unwrap(), 1.0);
        assert_eq!(geometry.fraction(-200.0).unwrap(), 0.0);
        assert_eq!(geometry.fraction(2000.0).unwrap(), 1.0);
        assert!(TimelineTrackGeometry::default().fraction(10.0).is_err());
        assert!(geometry.fraction(f32::NAN).is_err());
    }

    #[gpui::test]
    async fn laid_out_track_scrubs_using_its_actual_canvas_bounds(cx: &mut TestAppContext) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        panel.update(window_cx, |panel, cx| {
            let geometry = panel.track_geometry.get();
            assert!(geometry.width > 0.0);
            panel.controller.begin_scrub().unwrap();
            panel
                .scrub_at_x(geometry.left + geometry.width / 4.0, cx)
                .unwrap();
            assert_eq!(panel.controller.scrub_target_us(), Some(150));
            assert_eq!(
                panel.controller.pending_request().unwrap().operation,
                ReplayOperation::Seek {
                    sensor_time_us: 150,
                    reset_temporal_state: true,
                }
            );
            panel.controller.release_scrub().unwrap();
            let requests = panel.take_requests();
            assert_eq!(requests.len(), 1);
            assert_eq!(
                requests[0].operation,
                ReplayOperation::Seek {
                    sensor_time_us: 150,
                    reset_temporal_state: true,
                }
            );
        });
    }

    #[gpui::test]
    async fn mounted_nonzero_duration_track_emits_exact_seek_targets_after_resize(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        let mut recording = snapshot();
        recording.timeline.sensor_time_range =
            SensorTimeBounds::new(1_708_000, 66_451_259).unwrap();
        recording.timeline.cursor_us = 1_708_000;
        recording.timeline.previous_step_target_us = None;
        recording.timeline.next_step_target_us = Some(34_079_630);
        recording.validate().unwrap();

        for (width, height) in [(640.0, 480.0), (1024.0, 768.0), (1440.0, 900.0)] {
            window_cx.simulate_resize(gpui::size(px(width), px(height)));
            for (fraction, expected) in [
                (0.0, 1_708_000),
                (0.25, 17_893_815),
                (0.5, 34_079_630),
                (0.75, 50_265_444),
                (1.0, 66_451_259),
            ] {
                panel.update(window_cx, |panel, cx| {
                    panel.controller = controller();
                    panel
                        .controller
                        .accept_timeline(ReplaySessionGeneration(4), recording.clone())
                        .unwrap();
                    cx.notify();
                });
                window_cx.update(|window, app| window.draw(app).clear(app));
                window_cx.run_until_parked();
                let track = window_cx.debug_bounds("replay-timeline-track").unwrap();
                let scrubber = window_cx.debug_bounds("replay-timeline-scrubber").unwrap();
                let target = gpui::point(
                    scrubber.origin.x + scrubber.size.width * fraction,
                    scrubber.center().y,
                );
                window_cx.simulate_mouse_move(scrubber.center(), None, gpui::Modifiers::default());
                window_cx.simulate_mouse_down(
                    scrubber.center(),
                    MouseButton::Left,
                    gpui::Modifiers::default(),
                );
                window_cx.simulate_mouse_move(
                    target,
                    MouseButton::Left,
                    gpui::Modifiers::default(),
                );
                window_cx.simulate_mouse_up(target, MouseButton::Left, gpui::Modifiers::default());
                panel.read_with(window_cx, |panel, _| {
                    assert_eq!(panel.controller.scrub_target_us(), Some(expected));
                    assert_eq!(
                        panel.controller.pending_request().unwrap().operation,
                        ReplayOperation::Seek {
                            sensor_time_us: expected,
                            reset_temporal_state: true,
                        },
                    );
                    let geometry = panel.track_geometry.get();
                    assert_eq!(geometry.left, f32::from(track.origin.x));
                    assert_eq!(geometry.width, f32::from(track.size.width));
                });
            }
        }
    }

    #[gpui::test]
    async fn mounted_timeline_keyboard_seeks_end_and_escape_restores_drag_start(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|window, cx| {
            let panel = ReplayAnalysisPanel::new(cx);
            panel.focus_handle.focus(window, cx);
            panel
        });
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let focus_handle = panel.read_with(window_cx, |panel, _| panel.focus_handle.clone());
        window_cx.update(|window, app| focus_handle.focus(window, app));
        press_and_release_keys(window_cx, "end");
        let request = panel.update(window_cx, |panel, _| panel.take_requests().pop().unwrap());
        assert_eq!(
            request.operation,
            ReplayOperation::Seek {
                sensor_time_us: 300,
                reset_temporal_state: true,
            }
        );

        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            panel.controller.begin_scrub().unwrap();
            panel.controller.update_scrub(150).unwrap();
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.update(|window, app| focus_handle.focus(window, app));
        press_and_release_keys(window_cx, "escape");
        panel.read_with(window_cx, |panel, _| {
            assert_eq!(panel.controller.scrub_target_us(), Some(200));
            assert_eq!(
                panel.controller.pending_request().unwrap().operation,
                ReplayOperation::Seek {
                    sensor_time_us: 200,
                    reset_temporal_state: true,
                }
            );
        });
    }

    #[gpui::test]
    async fn panel_dispatch_failure_releases_pending_request(cx: &mut TestAppContext) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            panel.controller.request_seek(250).unwrap();
            panel.dispatch_requests(&crate::process_supervisor::Supervisor::new(), cx);
            assert!(panel.controller.pending_request().is_none());
            assert!(panel.controller.can_edit_filters());
            assert!(matches!(
                panel.controller.request,
                ReplayRequestState::Failed { .. }
            ));
            assert!(
                panel
                    .controller
                    .last_message()
                    .unwrap()
                    .contains("not delivered")
            );
            assert!(panel.take_requests().is_empty());
            assert!(panel.controller.request_playback(true).is_ok());
        });
    }

    #[gpui::test]
    async fn constructed_native_panel_uses_replay_only_gate_outside_replay_session(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let view_state = panel.read_with(window_cx, |panel, _| {
            (
                panel.controller.gate(),
                panel.controller.can_interact(),
                panel.gate_text(),
            )
        });
        assert_eq!(view_state.0, ReplayTransportGate::ReplayOnly);
        assert!(!view_state.1);
        assert!(
            view_state
                .2
                .contains("Replay controls need a replay recording")
        );
    }

    #[gpui::test]
    async fn mounted_workspace_keeps_rerun_and_filter_actions_visible_without_a_nested_scroll(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        window_cx.simulate_resize(gpui::size(px(640.), px(480.)));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            panel.filter_drawer_explicit = true;
            panel.filter_drawer_open = true;
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let track = window_cx.debug_bounds("replay-timeline-track").unwrap();
        assert_eq!(track.size.height, px(36.));
        for id in [
            "replay-compact-actions",
            "replay-native-analysis",
            "replay-filter-rail",
            "replay-filter-action-bar",
            "replay-filter-apply",
            "replay-filter-reset",
            "replay-filter-bypass",
            "replay-filter-counts",
            "replay-secondary-tools-toggle",
        ] {
            assert!(
                window_cx.debug_bounds(id).is_some(),
                "{id} must be visible in the normal replay workspace"
            );
        }
        assert!(
            window_cx
                .debug_bounds("replay-secondary-tools-content")
                .is_none()
        );
        assert!(window_cx.debug_bounds("replay-export-clip").is_none());
        let disclosure = window_cx
            .debug_bounds("replay-secondary-tools-toggle")
            .unwrap();
        assert!(disclosure.size.height > px(0.));
        window_cx.simulate_resize(gpui::size(px(1024.), px(900.)));
        panel.update(window_cx, |panel, cx| {
            panel.activate(PanelAction::ToggleSecondaryTools, cx);
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        assert!(
            panel.read_with(window_cx, |panel, _| panel.secondary_tools_open),
            "the export and details disclosure should open"
        );
        for id in [
            "replay-secondary-tools-content",
            "replay-export-clip",
            "replay-native-array-export",
            "replay-technical-details",
        ] {
            assert!(
                window_cx.debug_bounds(id).is_some(),
                "secondary tool {id} should appear in its own disclosure"
            );
        }
        let resized_track = window_cx.debug_bounds("replay-timeline-track").unwrap();
        assert_eq!(resized_track.size.height, px(36.));
        assert!(
            window_cx.debug_bounds("replay-filter-apply").is_some(),
            "the filter action bar must not move behind the disclosure"
        );
    }

    #[gpui::test]
    async fn native_event_controls_open_the_source_without_starting_capture_replay(
        cx: &mut TestAppContext,
    ) {
        let source = temporary_mcap("native-controls");
        let (viewer_root, viewer_app) = fake_rerun_application("native-controls");
        let (panel, window_cx) = cx.add_window_view(move |_, cx| {
            ReplayAnalysisPanel::new_with_rerun_application(cx, viewer_app)
        });
        assert!(!panel.read_with(window_cx, |panel, _| panel.native_job_enabled()));
        let mut host = ReplayHostContext {
            source: Source::Replay,
            replay_session_active: true,
            source_generation: Some(1),
            export_directory: PathBuf::from("/exports"),
            ..Default::default()
        };
        panel.update(window_cx, |panel, cx| {
            panel.set_host_context(host.clone(), cx);
            panel.set_native_source_path(Some(source.clone()), cx);
        });
        assert!(panel.read_with(window_cx, |panel, _| panel.native_job_enabled()));
        host.recording_active = true;
        panel.update(window_cx, |panel, cx| {
            panel.set_host_context(host.clone(), cx);
            assert!(!panel.native_job_enabled());
            panel.activate(PanelAction::AnalyzeNativeReplay, cx);
            assert_eq!(
                panel.native_event_job.snapshot().status,
                native_event_job::NativeEventJobStatus::Idle
            );
            assert_eq!(
                panel.message.as_deref(),
                Some("Stop recording before opening Rerun or exporting event arrays.")
            );
            panel.activate(PanelAction::ExportNativeReplay, cx);
            assert_eq!(
                panel.native_event_job.snapshot().status,
                native_event_job::NativeEventJobStatus::Idle
            );
        });
        host.recording_active = false;
        host.replay_session_active = false;
        panel.update(window_cx, |panel, cx| panel.set_host_context(host, cx));
        assert!(panel.read_with(window_cx, |panel, _| panel.native_job_enabled()));
        assert!(!panel.read_with(window_cx, |panel, _| panel.rerun_link.enabled()));

        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let _ = std::fs::remove_file(source);
        let _ = std::fs::remove_dir_all(viewer_root);
    }

    #[test]
    fn rerun_details_disclose_exact_rows_sampling_window_and_display_capacities() {
        let selected = rerun_details_text(
            Some(native_event_job::NativeEventJobKind::InspectInterval {
                start_us: 1_000_000,
                end_us_exclusive: 2_000_000,
                roi: None,
            }),
            "/recordings/fixture.mcap",
        );
        assert!(selected.contains("[1000000, 2000000) µs"), "{selected}");
        assert!(selected.contains("stride 1"), "{selected}");
        assert!(
            selected.contains(&format!(
                "capacity {MAX_DISPLAYED_EVENTS_PER_POLARITY} per polarity"
            )),
            "{selected}"
        );
        assert!(
            selected.contains(&format!("{MAX_DISPLAYED_TRIGGER_EDGES} trigger edges")),
            "{selected}"
        );
        assert!(
            selected.contains("selecting logged event rows, not summed snapshots"),
            "{selected}"
        );
        let overview = rerun_details_text(None, "/recordings/fixture.mcap");
        assert!(
            overview.contains("Bounded overview sample per polarity across the whole recording"),
            "{overview}"
        );
        assert!(
            overview.contains(&format!(
                "stride increases above {OVERVIEW_STRIDE} when validated event totals would exceed the display capacity"
            )),
            "{overview}"
        );
        assert!(
            overview.contains("All decoded events in each 50 ms window"),
            "{overview}"
        );
        assert!(
            overview.contains("selecting logged event rows, not summed snapshots"),
            "{overview}"
        );
        let full = rerun_details_text(
            Some(native_event_job::NativeEventJobKind::AnalyzeRerun {
                start_us: 0,
                roi: None,
            }),
            "/recordings/fixture.mcap",
        );
        assert!(full.contains("beginning of the recording"), "{full}");
        assert!(full.contains("across the whole recording"), "{full}");
        let cursor = rerun_details_text(
            Some(native_event_job::NativeEventJobKind::AnalyzeRerun {
                start_us: 1_234_567,
                roi: None,
            }),
            "/recordings/fixture.mcap",
        );
        assert!(
            cursor.contains("Start · 1234567 µs sensor time"),
            "{cursor}"
        );
        assert!(cursor.contains("from the current position"), "{cursor}");
        let roi_selected = rerun_details_text(
            Some(native_event_job::NativeEventJobKind::InspectInterval {
                start_us: 1_000_000,
                end_us_exclusive: 1_650_000,
                roi: Some(SpatialRoi::new(608, 328, 672, 392).unwrap()),
            }),
            "/recordings/fixture.mcap",
        );
        assert!(
            roi_selected.contains("Spatial ROI · X [608, 672) · Y [328, 392) px"),
            "{roi_selected}"
        );
    }

    #[gpui::test]
    async fn open_in_rerun_forwards_active_spatial_roi_and_selected_range(cx: &mut TestAppContext) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            assert_eq!(panel.active_spatial_roi(), None);
            panel.set_spatial_roi(
                SpatialROIFilter {
                    x_min: 600,
                    y_min: 320,
                    x_max_exclusive: 664,
                    y_max_exclusive: 384,
                },
                cx,
            );
            assert_eq!(
                panel.active_spatial_roi(),
                Some(SpatialRoi::new(600, 320, 664, 384).unwrap())
            );
        });
    }

    #[gpui::test]
    async fn rerun_details_are_disclosed_without_repeating_success_or_hiding_errors(
        cx: &mut TestAppContext,
    ) {
        use native_event_job::{NativeEventJobKind, NativeEventJobStatus};

        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        window_cx.simulate_resize(gpui::size(px(1024.), px(900.)));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            panel.secondary_tools_open = true;
            panel.native_source_path = Some(PathBuf::from("/recordings/fixture.mcap"));
            panel.native_event_job_snapshot.kind = Some(NativeEventJobKind::AnalyzeRerun {
                start_us: 200,
                roi: None,
            });
            panel.native_event_job_snapshot.status = NativeEventJobStatus::Completed {
                summary: "Rerun opened independently. Its importer owns loading.".into(),
            };
            assert_eq!(panel.rerun_status_label(), "Opened · Independent");
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        assert!(
            window_cx
                .debug_bounds("replay-rerun-clock-status")
                .is_some()
        );
        assert!(window_cx.debug_bounds("replay-rerun-details").is_none());
        assert!(window_cx.debug_bounds("replay-native-job-status").is_none());
        assert!(
            window_cx
                .debug_bounds("replay-native-job-destination")
                .is_none()
        );
        assert!(
            window_cx
                .debug_bounds("replay-native-array-export")
                .is_some()
        );

        for expanded in [true, false] {
            let button = window_cx
                .debug_bounds("replay-rerun-details-toggle")
                .unwrap();
            window_cx.simulate_mouse_move(button.center(), None, gpui::Modifiers::default());
            window_cx.simulate_mouse_down(
                button.center(),
                MouseButton::Left,
                gpui::Modifiers::default(),
            );
            window_cx.simulate_mouse_up(
                button.center(),
                MouseButton::Left,
                gpui::Modifiers::default(),
            );
            window_cx.update(|window, app| window.draw(app).clear(app));
            window_cx.run_until_parked();
            assert_eq!(
                panel.read_with(window_cx, |panel, _| panel.rerun_details_open),
                expanded
            );
            assert_eq!(
                window_cx.debug_bounds("replay-rerun-details").is_some(),
                expanded
            );
        }

        panel.update(window_cx, |panel, cx| {
            panel.native_event_job_snapshot.status = NativeEventJobStatus::Failed {
                message: "Cannot read the selected recording. Choose an existing MCAP.".into(),
            };
            assert_eq!(panel.rerun_status_label(), "Could not open");
            assert!(!panel.rerun_details_open);
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        assert!(window_cx.debug_bounds("replay-native-job-status").is_some());
        assert!(window_cx.debug_bounds("replay-rerun-details").is_none());
    }

    #[gpui::test]
    async fn constructed_native_panel_renders_inactive_and_failed_replay_states(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let idle_camera = panel.read_with(window_cx, |panel, _| {
            (
                panel.controller.gate(),
                panel.controller.can_interact(),
                panel.gate_text(),
            )
        });
        assert_eq!(idle_camera.0, ReplayTransportGate::ReplayOnly);
        assert!(!idle_camera.1);
        assert!(!idle_camera.2.contains("not connected"));

        panel.update(window_cx, |panel, cx| {
            panel.set_host_context(
                ReplayHostContext {
                    source: Source::Replay,
                    live_session_active: false,
                    live_recording_active: false,
                    replay_session_active: true,
                    source_generation: None,
                    replay_analysis_error: None,
                    replay_completed: false,
                    export_directory: PathBuf::from("/exports"),
                    recording_active: false,
                },
                cx,
            );
        });
        let connecting = panel.read_with(window_cx, |panel, _| {
            (
                panel.controller.gate(),
                panel.controller.can_interact(),
                panel.gate_text(),
            )
        });
        assert_eq!(connecting.0, ReplayTransportGate::Connecting);
        assert!(!connecting.1);
        assert!(connecting.2.contains("Preparing replay"));

        panel.update(window_cx, |panel, cx| {
            panel.set_host_context(
                ReplayHostContext {
                    source: Source::Replay,
                    live_session_active: false,
                    live_recording_active: false,
                    replay_session_active: false,
                    source_generation: Some(1),
                    replay_analysis_error: None,
                    replay_completed: false,
                    export_directory: PathBuf::from("/exports"),
                    recording_active: false,
                },
                cx,
            );
        });
        let inactive = panel.read_with(window_cx, |panel, _| {
            (
                panel.controller.gate(),
                panel.controller.can_interact(),
                panel.gate_text(),
            )
        });
        assert_eq!(inactive.0, ReplayTransportGate::Inactive);
        assert!(!inactive.1);
        assert!(inactive.2.contains("Open a recording"));
        assert!(!inactive.2.contains("not connected"));

        panel.update(window_cx, |panel, cx| {
            panel.set_host_context(
                ReplayHostContext {
                    source: Source::Replay,
                    live_session_active: false,
                    live_recording_active: false,
                    replay_session_active: false,
                    source_generation: Some(1),
                    replay_analysis_error: None,
                    replay_completed: true,
                    export_directory: PathBuf::from("/exports"),
                    recording_active: false,
                },
                cx,
            );
        });
        let completed = panel.read_with(window_cx, |panel, _| {
            (
                panel.controller.gate(),
                panel.controller.can_interact(),
                panel.gate_text(),
            )
        });
        assert_eq!(completed.0, ReplayTransportGate::Inactive);
        assert!(!completed.1);
        assert!(completed.2.contains("Replay finished"));
        assert!(completed.2.contains("Replay from Start"));
        assert!(!completed.2.contains("Replay could not open"));

        panel.update(window_cx, |panel, cx| {
            panel.set_host_context(
                ReplayHostContext {
                    source: Source::Replay,
                    live_session_active: false,
                    live_recording_active: false,
                    replay_session_active: false,
                    source_generation: Some(1),
                    replay_analysis_error: Some("invalid MCAP header".into()),
                    replay_completed: false,
                    export_directory: PathBuf::from("/exports"),
                    recording_active: false,
                },
                cx,
            );
        });
        let failed = panel.read_with(window_cx, |panel, _| {
            (
                panel.controller.gate(),
                panel.controller.can_interact(),
                panel.gate_text(),
            )
        });
        assert_eq!(failed.0, ReplayTransportGate::Failed);
        assert!(!failed.1);
        assert!(failed.2.contains("Replay could not open"));
        assert!(failed.2.contains("Choose the recording again"));
    }

    #[gpui::test]
    async fn focused_timeline_keyboard_activation_queues_the_sensor_time_step(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let focused = window_cx.update(|window, app| {
            panel.update(app, |panel, cx| {
                panel.set_host_context(
                    ReplayHostContext {
                        source: Source::Replay,
                        live_session_active: false,
                        live_recording_active: false,
                        replay_session_active: true,
                        source_generation: Some(1),
                        replay_analysis_error: None,
                        replay_completed: false,
                        export_directory: PathBuf::from("/exports"),
                        recording_active: false,
                    },
                    cx,
                );
                panel
                    .accept_timeline(ReplaySessionGeneration(3), snapshot(), cx)
                    .unwrap();
                panel.focus_handle.focus(window, cx);
                panel.focus_handle.is_focused(window)
            })
        });
        assert!(focused);
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.simulate_keystrokes(".");
        let pending = panel.read_with(window_cx, |panel, _| {
            panel.controller.pending_request().cloned()
        });
        assert_eq!(
            pending.map(|request| request.operation),
            Some(ReplayOperation::StepForward {
                from_sensor_time_us: 200,
                to_sensor_time_us: 220,
                reset_temporal_state: true,
            })
        );
    }

    #[gpui::test]
    async fn focused_timeline_space_toggles_playback(cx: &mut TestAppContext) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let focus_handle = panel.read_with(window_cx, |panel, _| panel.focus_handle.clone());
        window_cx.update(|window, app| focus_handle.focus(window, app));
        window_cx.simulate_keystrokes("space");
        panel.update(window_cx, |panel, _| {
            assert_eq!(
                panel
                    .controller
                    .pending_request()
                    .map(|request| &request.operation),
                Some(&ReplayOperation::SetPlayback { playing: true })
            );
        });
    }

    #[gpui::test]
    async fn focused_timeline_youtube_seeks_clamp_to_the_recording_bounds(cx: &mut TestAppContext) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let focus_handle = panel.read_with(window_cx, |panel, _| panel.focus_handle.clone());
        window_cx.update(|window, app| focus_handle.focus(window, app));
        window_cx.simulate_keystrokes("right");
        panel.update(window_cx, |panel, _| {
            assert_eq!(
                panel
                    .controller
                    .pending_request()
                    .map(|request| &request.operation),
                Some(&ReplayOperation::Seek {
                    sensor_time_us: 300,
                    reset_temporal_state: true,
                })
            );
        });
        panel.update(window_cx, |panel, cx| {
            panel.controller.request = ReplayRequestState::Idle;
            panel.controller.seek_settle_target_us = None;
            panel
                .controller
                .connected
                .as_mut()
                .unwrap()
                .1
                .timeline
                .cursor_us = 200;
            panel
                .playback_shortcuts
                .replace(PlaybackAction::SeekForwardLong, "n")
                .unwrap();
            cx.notify();
        });
        window_cx.simulate_keystrokes("n");
        panel.update(window_cx, |panel, _| {
            assert_eq!(
                panel
                    .controller
                    .pending_request()
                    .map(|request| &request.operation),
                Some(&ReplayOperation::Seek {
                    sensor_time_us: 300,
                    reset_temporal_state: true,
                })
            );
        });
    }

    #[test]
    fn rerun_short_reasons_name_the_cause_and_next_check() {
        assert_eq!(
            rerun_short_reason(
                "The packaged Rerun viewer is missing its Rerun executable. Reinstall Prophesee Capture."
            ),
            "check Rerun app"
        );
        assert_eq!(
            rerun_short_reason(
                "The replay MCAP is missing at /tmp/a.mcap. Reselect the recording."
            ),
            "check source"
        );
        assert_eq!(
            rerun_short_reason("Another event job is still running. Cancel it or wait."),
            "job running"
        );
        assert_eq!(
            rerun_short_reason("Stop recording before opening Rerun."),
            "stop recording"
        );
        assert_eq!(
            rerun_short_reason("Open a validated replay recording to inspect it in Rerun."),
            "no recording"
        );
        assert_eq!(
            rerun_short_reason("Switch to Replay and open a recording to inspect it in Rerun."),
            "replay only"
        );
    }

    #[test]
    fn filter_summaries_and_counts_preserve_half_open_units_and_exact_values() {
        let temporal = temporal_chain();
        assert_eq!(temporal.filters[0].summary(), "[120, 300) µs");
        let roi = ReplayFilterSpec::SpatialRoi(SpatialROIFilter {
            x_min: 0,
            y_min: 0,
            x_max_exclusive: 1280,
            y_max_exclusive: 720,
        });
        assert_eq!(roi.summary(), "X [0, 1280) · Y [0, 720) px");
        let polarity = ReplayFilterSpec::Polarity(PolarityFilter {
            include_on: true,
            include_off: false,
        });
        assert_eq!(polarity.summary(), "ON only");
        let (total, stages) = filter_count_lines(&temporal_counts());
        assert_eq!(
            total,
            "Applied counts · input 10,000 · retained 6,000 · rejected 4,000"
        );
        assert_eq!(
            stages,
            vec!["Temporal range · 6,000 kept · 4,000 rejected".to_string()]
        );
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(1_000), "1,000");
        assert_eq!(format_count(1_234_567_890), "1,234,567,890");
    }

    #[gpui::test]
    async fn mounted_filter_action_bar_stays_outside_the_scrolling_chain(cx: &mut TestAppContext) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        window_cx.simulate_resize(gpui::size(px(640.), px(480.)));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            panel.filter_drawer_explicit = true;
            panel.filter_drawer_open = true;
            for kind in [
                ReplayFilterKind::TemporalRange,
                ReplayFilterKind::SpatialRoi,
                ReplayFilterKind::Polarity,
                ReplayFilterKind::PerPixelRefractory,
                ReplayFilterKind::SpatiotemporalNeighbor,
            ] {
                panel.controller.add_filter(kind).unwrap();
            }
            panel.selected_filter = Some(0);
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let chain = window_cx.debug_bounds("replay-filter-chain").unwrap();
        let action_bar = window_cx.debug_bounds("replay-filter-action-bar").unwrap();
        assert!(
            action_bar.bottom() <= chain.origin.y + px(1.),
            "the action bar must stay above the scrolling list"
        );
        assert!(chain.size.height <= px(ui_design::FILTER_CHAIN_MAX_HEIGHT) + px(1.));
        for id in [
            "replay-filter-apply",
            "replay-filter-reset",
            "replay-filter-bypass",
        ] {
            let bounds = window_cx.debug_bounds(id).unwrap();
            assert!(
                bounds.bottom() <= chain.origin.y + px(1.),
                "{id} must not sit inside the chain scroller"
            );
        }
        let initial_editor = window_cx.debug_bounds("replay-filter-editor").unwrap();
        assert!(initial_editor.size.height > px(0.));
        panel.update(window_cx, |panel, cx| {
            panel.activate(PanelAction::SelectFilter(4), cx);
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let chain = window_cx.debug_bounds("replay-filter-chain").unwrap();
        let visible_rows = [
            "replay-filter-row-0",
            "replay-filter-row-1",
            "replay-filter-row-2",
            "replay-filter-row-3",
            "replay-filter-row-4",
        ]
        .into_iter()
        .filter_map(|id| window_cx.debug_bounds(id).map(|bounds| (id, bounds)))
        .collect::<Vec<_>>();
        assert_eq!(visible_rows.len(), 5, "rows: {visible_rows:?}");
        let row = window_cx.debug_bounds("replay-filter-row-4").unwrap();
        let fully_visible =
            row.origin.y >= chain.origin.y - px(1.) && row.bottom() <= chain.bottom() + px(1.);
        let top_aligned = (row.origin.y - chain.origin.y).abs() <= px(1.);
        assert!(
            fully_visible || (row.size.height > chain.size.height && top_aligned),
            "selecting the last filter must reveal it: chain {chain:?}, row {row:?}, rows {visible_rows:?}, top {}, bottom {}",
            panel.read_with(window_cx, |panel, _| panel.filter_scroll.top_item()),
            panel.read_with(window_cx, |panel, _| panel.filter_scroll.bottom_item()),
        );
        let editor = window_cx.debug_bounds("replay-filter-editor").unwrap();
        assert!(editor.origin.y >= chain.origin.y);
        assert!(
            window_cx.debug_bounds("replay-filter-apply").is_some(),
            "Apply stays visible while the chain scrolls"
        );
        panel.update(window_cx, |panel, cx| {
            panel.filter_scroll.scroll_to_item(0);
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let focus = panel.read_with(window_cx, |panel, _| panel.filter_row_focus[4].clone());
        window_cx.update(|window, app| focus.focus(window, app));
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let chain = window_cx.debug_bounds("replay-filter-chain").unwrap();
        let row = window_cx.debug_bounds("replay-filter-row-4").unwrap();
        let fully_visible =
            row.origin.y >= chain.origin.y - px(1.) && row.bottom() <= chain.bottom() + px(1.);
        let top_aligned = (row.origin.y - chain.origin.y).abs() <= px(1.);
        assert!(
            fully_visible || (row.size.height > chain.size.height && top_aligned),
            "keyboard focus must reveal the focused filter: chain {chain:?}, row {row:?}"
        );
    }

    #[gpui::test]
    async fn mounted_filter_focus_reveals_editor_and_counts_beside_the_chain(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        window_cx.simulate_resize(gpui::size(px(1024.), px(768.)));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller_with_applied_temporal_chain();
            panel.selected_filter = Some(0);
            panel.filter_drawer_explicit = true;
            panel.filter_drawer_open = true;
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let counts = window_cx.debug_bounds("replay-filter-counts").unwrap();
        let chain = window_cx.debug_bounds("replay-filter-chain").unwrap();
        assert!(
            counts.bottom() <= chain.origin.y + px(1.),
            "applied counts must sit above the chain without scrolling"
        );
        assert!(window_cx.debug_bounds("replay-filter-editor").is_some());
        let start = window_cx
            .debug_bounds("replay-filter-parameter-0-start-us")
            .unwrap();
        assert!(start.size.width > px(0.));
        assert!(
            window_cx
                .debug_bounds("replay-filter-parameter-0-end-us-exclusive")
                .is_some()
        );
        panel.update(window_cx, |panel, cx| {
            panel
                .controller
                .update_filter_parameter(
                    ReplayFilterField {
                        index: 0,
                        parameter: FilterParameter::TemporalStart,
                    },
                    "150",
                )
                .unwrap();
            assert!(panel.controller.filters_dirty());
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let apply = window_cx.debug_bounds("replay-filter-apply").unwrap();
        window_cx.simulate_mouse_move(apply.center(), None, gpui::Modifiers::default());
        window_cx.simulate_mouse_down(
            apply.center(),
            MouseButton::Left,
            gpui::Modifiers::default(),
        );
        window_cx.simulate_mouse_up(
            apply.center(),
            MouseButton::Left,
            gpui::Modifiers::default(),
        );
        panel.read_with(window_cx, |panel, _| {
            let request = panel.controller.pending_request().unwrap();
            let ReplayOperation::SetFilters {
                filters,
                preserve_original_events,
                reset_temporal_state,
            } = &request.operation
            else {
                panic!("expected a typed SetFilters request");
            };
            assert_eq!(
                filters.filters,
                vec![ReplayFilterSpec::TemporalRange(TemporalRangeFilter {
                    start_us: 150,
                    end_us_exclusive: 300,
                })]
            );
            assert!(preserve_original_events);
            assert!(reset_temporal_state);
        });
    }

    #[gpui::test]
    async fn mounted_filter_field_keyboard_editing_commits_or_cancels_the_draft(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        window_cx.simulate_resize(gpui::size(px(1024.), px(900.)));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller_with_applied_temporal_chain();
            panel.selected_filter = Some(0);
            panel.filter_drawer_explicit = true;
            panel.filter_drawer_open = true;
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let field = window_cx
            .debug_bounds("replay-filter-parameter-0-start-us")
            .unwrap();
        window_cx.simulate_mouse_move(field.center(), None, gpui::Modifiers::default());
        window_cx.simulate_mouse_down(
            field.center(),
            MouseButton::Left,
            gpui::Modifiers::default(),
        );
        window_cx.simulate_mouse_up(
            field.center(),
            MouseButton::Left,
            gpui::Modifiers::default(),
        );
        window_cx.update(|window, app| window.draw(app).clear(app));
        panel.read_with(window_cx, |panel, _| {
            assert_eq!(
                panel.editing_filter,
                Some(ReplayFilterField {
                    index: 0,
                    parameter: FilterParameter::TemporalStart,
                })
            );
            assert_eq!(panel.edit_buffer, "120");
        });
        press_and_release_keys(window_cx, "backspace backspace backspace 1 5 0 enter");
        panel.read_with(window_cx, |panel, _| {
            assert_eq!(panel.editing_filter, None);
            assert_eq!(
                panel.controller.draft_filters().unwrap().filters,
                vec![ReplayFilterSpec::TemporalRange(TemporalRangeFilter {
                    start_us: 150,
                    end_us_exclusive: 300,
                })]
            );
            assert!(panel.controller.filters_dirty());
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let field = window_cx
            .debug_bounds("replay-filter-parameter-0-start-us")
            .unwrap();
        window_cx.simulate_mouse_move(field.center(), None, gpui::Modifiers::default());
        window_cx.simulate_mouse_down(
            field.center(),
            MouseButton::Left,
            gpui::Modifiers::default(),
        );
        window_cx.simulate_mouse_up(
            field.center(),
            MouseButton::Left,
            gpui::Modifiers::default(),
        );
        window_cx.update(|window, app| window.draw(app).clear(app));
        press_and_release_keys(window_cx, "backspace 9 escape");
        panel.read_with(window_cx, |panel, _| {
            assert_eq!(panel.editing_filter, None);
            assert_eq!(
                panel.controller.draft_filters().unwrap().filters,
                vec![ReplayFilterSpec::TemporalRange(TemporalRangeFilter {
                    start_us: 150,
                    end_us_exclusive: 300,
                })]
            );
        });
    }

    #[gpui::test]
    async fn mounted_filter_off_keeps_its_configuration_and_leaves_the_draft_chain(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        window_cx.simulate_resize(gpui::size(px(1024.), px(768.)));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller_with_applied_temporal_chain();
            panel.selected_filter = Some(0);
            panel.filter_drawer_explicit = true;
            panel.filter_drawer_open = true;
            cx.notify();
        });
        let original = panel.read_with(window_cx, |panel, _| {
            panel.controller.draft_filters().unwrap().filters[0].clone()
        });
        assert!(!panel.read_with(window_cx, |panel, _| panel.controller.filters_dirty()));
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        assert!(window_cx.debug_bounds("replay-filter-row-0").is_some());
        assert!(window_cx.debug_bounds("replay-filter-editor").is_some());
        panel.update(window_cx, |panel, cx| {
            panel.activate(PanelAction::DisableFilter(0), cx);
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        panel.read_with(window_cx, |panel, _| {
            assert!(panel.controller.draft_filters().unwrap().filters.is_empty());
            assert_eq!(panel.disabled_filters.len(), 1);
            assert!(panel.controller.filters_dirty());
            assert_eq!(panel.selected_filter, None);
        });
        assert!(window_cx.debug_bounds("replay-filter-row-0").is_none());
        assert!(
            window_cx
                .debug_bounds("replay-filter-disabled-row-0")
                .is_some()
        );
        assert!(window_cx.debug_bounds("replay-filter-enable-0").is_some());
        panel.update(window_cx, |panel, cx| {
            panel.activate(PanelAction::EnableFilter(0), cx);
        });
        panel.read_with(window_cx, |panel, _| {
            assert_eq!(
                panel.controller.draft_filters().unwrap().filters,
                vec![original.clone()]
            );
            assert!(panel.disabled_filters.is_empty());
            assert_eq!(panel.selected_filter, Some(0));
            assert!(!panel.controller.filters_dirty());
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        assert!(window_cx.debug_bounds("replay-filter-row-0").is_some());
        assert!(
            window_cx
                .debug_bounds("replay-filter-disabled-row-0")
                .is_none()
        );
        panel.update(window_cx, |panel, cx| {
            panel.activate(PanelAction::DisableFilter(0), cx);
            panel.activate(PanelAction::AddFilter(ReplayFilterKind::TemporalRange), cx);
        });
        panel.read_with(window_cx, |panel, _| {
            assert_eq!(
                panel.controller.draft_filters().unwrap().filters,
                vec![original.clone()]
            );
            assert!(panel.disabled_filters.is_empty());
        });
        panel.update(window_cx, |panel, cx| {
            panel.activate(PanelAction::DisableFilter(0), cx);
            panel.activate(PanelAction::RemoveDisabledFilter(0), cx);
        });
        panel.read_with(window_cx, |panel, _| {
            assert!(panel.disabled_filters.is_empty());
            assert!(panel.controller.draft_filters().unwrap().filters.is_empty());
        });
    }

    #[gpui::test]
    async fn mounted_filter_rail_holds_actions_and_bounds_at_minimum_size_and_scaled_text(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        window_cx.simulate_resize(gpui::size(px(640.), px(480.)));
        window_cx.update(|window, _app| window.set_rem_size(px(32.)));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller_with_applied_temporal_chain();
            panel.selected_filter = Some(0);
            panel.filter_drawer_explicit = true;
            panel.filter_drawer_open = true;
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let panel_bounds = window_cx.debug_bounds("replay-analysis-panel").unwrap();
        assert!(panel_bounds.size.width <= px(640.));
        let chain = window_cx.debug_bounds("replay-filter-chain").unwrap();
        let rem_size = window_cx.update(|window, _app| window.rem_size());
        assert!(
            chain.size.height
                <= gpui::Rems(ui_design::FILTER_CHAIN_MAX_HEIGHT_REM).to_pixels(rem_size) + px(1.)
        );
        assert!(
            chain.size.height > px(200.),
            "filter chain must grow with the rem size at 200 percent text"
        );
        for id in [
            "replay-filter-apply",
            "replay-filter-reset",
            "replay-filter-bypass",
            "replay-filter-editor",
            "replay-native-analysis",
        ] {
            let bounds = window_cx.debug_bounds(id).unwrap();
            assert!(bounds.size.width > px(0.), "{id} has no width");
            assert!(bounds.size.height > px(0.), "{id} has no height");
            assert!(bounds.origin.x >= panel_bounds.origin.x - px(1.));
            assert!(
                bounds.right() <= panel_bounds.right() + px(1.),
                "{id} escaped the panel: {bounds:?} in {panel_bounds:?}"
            );
        }
        let apply = window_cx.debug_bounds("replay-filter-apply").unwrap();
        assert!(
            apply.bottom() <= chain.origin.y + px(1.),
            "Apply must stay above the chain at 200 percent text"
        );
        let editor = window_cx.debug_bounds("replay-filter-editor").unwrap();
        assert!(editor.origin.x >= panel_bounds.origin.x);
        assert!(editor.right() <= panel_bounds.right() + px(1.));
    }

    #[gpui::test]
    async fn mounted_filter_reorder_keeps_the_edited_filter_selected(cx: &mut TestAppContext) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        window_cx.simulate_resize(gpui::size(px(1024.), px(900.)));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            panel
                .controller
                .add_filter(ReplayFilterKind::TemporalRange)
                .unwrap();
            panel
                .controller
                .add_filter(ReplayFilterKind::Polarity)
                .unwrap();
            panel.filter_drawer_explicit = true;
            panel.filter_drawer_open = true;
            panel.selected_filter = Some(0);
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let target = window_cx.debug_bounds("replay-filter-select-0").unwrap();
        window_cx.simulate_mouse_move(target.center(), None, gpui::Modifiers::default());
        window_cx.simulate_mouse_down(
            target.center(),
            MouseButton::Left,
            gpui::Modifiers::default(),
        );
        window_cx.simulate_mouse_up(
            target.center(),
            MouseButton::Left,
            gpui::Modifiers::default(),
        );
        panel.read_with(window_cx, |panel, _| {
            assert_eq!(panel.selected_filter, Some(0))
        });
        panel.update(window_cx, |panel, cx| {
            panel.activate(PanelAction::MoveFilterDown(0), cx);
        });
        panel.read_with(window_cx, |panel, _| {
            assert_eq!(
                panel.controller.draft_filters().unwrap().kind_order(),
                vec![ReplayFilterKind::Polarity, ReplayFilterKind::TemporalRange]
            );
            assert_eq!(panel.selected_filter, Some(1));
            assert_eq!(
                panel.editing_filter.map(|field| field.index),
                None,
                "reordering clears a half-finished field edit"
            );
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        assert!(
            window_cx
                .debug_bounds("replay-filter-parameter-1-start-us")
                .is_some(),
            "the editor follows the reordered filter"
        );
    }

    #[gpui::test]
    async fn rerun_preflight_explains_a_missing_source_before_the_action(cx: &mut TestAppContext) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        let missing =
            std::env::temp_dir().join(format!("pcap-n51-36-7-missing-{}.mcap", std::process::id()));
        let _ = std::fs::remove_file(&missing);
        panel.update(window_cx, |panel, cx| {
            panel.set_host_context(
                ReplayHostContext {
                    source: Source::Replay,
                    replay_session_active: true,
                    source_generation: Some(1),
                    export_directory: PathBuf::from("/exports"),
                    recording_active: false,
                    ..Default::default()
                },
                cx,
            );
            panel.set_native_source_path(Some(missing.clone()), cx);
            assert!(!panel.native_job_enabled());
            let reason = panel.rerun_unavailable_reason().unwrap();
            assert!(reason.contains("missing"), "{reason}");
            assert_eq!(panel.rerun_unavailable_short_reason(), Some("check source"));
        });
        window_cx.simulate_resize(gpui::size(px(1024.), px(900.)));
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        assert!(window_cx.debug_bounds("replay-rerun-unavailable").is_some());
    }

    #[gpui::test]
    async fn mounted_compact_replay_workspace_collapses_filters_but_keeps_open_in_rerun(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        window_cx.simulate_resize(gpui::size(px(640.), px(480.)));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let actions = window_cx.debug_bounds("replay-compact-actions").unwrap();
        assert!(
            actions.bottom() <= px(272.),
            "the compact workspace must leave room for the event image: {actions:?}"
        );
        for id in [
            "replay-compact-actions",
            "replay-native-analysis",
            "replay-filter-drawer-toggle",
            "replay-secondary-tools-toggle",
        ] {
            assert!(
                window_cx.debug_bounds(id).is_some(),
                "{id} must stay visible in the compact workspace"
            );
        }
        assert!(window_cx.debug_bounds("replay-filter-rail").is_none());
        assert!(window_cx.debug_bounds("replay-filter-apply").is_none());
        panel.update(window_cx, |panel, cx| {
            panel.activate(PanelAction::ToggleFilterDrawer, cx);
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        assert!(panel.read_with(window_cx, |panel, _| panel.filter_drawer_open));
        assert!(window_cx.debug_bounds("replay-filter-rail").is_some());
        assert!(window_cx.debug_bounds("replay-filter-apply").is_some());
    }

    #[gpui::test]
    async fn mounted_open_in_rerun_is_visible_and_states_why_it_is_unavailable(
        cx: &mut TestAppContext,
    ) {
        let source = temporary_mcap("rerun-reason");
        let (viewer_root, viewer_app) = fake_rerun_application("rerun-reason");
        let (panel, window_cx) = cx.add_window_view(move |_, cx| {
            ReplayAnalysisPanel::new_with_rerun_application(cx, viewer_app)
        });
        window_cx.simulate_resize(gpui::size(px(1024.), px(900.)));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        assert!(window_cx.debug_bounds("replay-native-analysis").is_some());
        assert!(window_cx.debug_bounds("replay-rerun-link").is_some());
        assert!(
            window_cx
                .debug_bounds("replay-rerun-details-toggle")
                .is_some()
        );
        assert_eq!(
            panel
                .read_with(window_cx, |panel, _| panel.rerun_unavailable_reason())
                .as_deref(),
            Some("Open a validated replay recording to inspect it in Rerun.")
        );
        assert!(window_cx.debug_bounds("replay-rerun-unavailable").is_some());

        panel.update(window_cx, |panel, cx| {
            panel.set_native_source_path(Some(source.clone()), cx);
            panel.set_host_context(
                ReplayHostContext {
                    source: Source::Replay,
                    replay_session_active: true,
                    source_generation: Some(1),
                    export_directory: PathBuf::from("/exports"),
                    recording_active: true,
                    ..Default::default()
                },
                cx,
            );
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        assert_eq!(
            panel
                .read_with(window_cx, |panel, _| panel.rerun_unavailable_reason())
                .as_deref(),
            Some("Stop recording before opening Rerun.")
        );
        assert!(window_cx.debug_bounds("replay-rerun-unavailable").is_some());

        panel.update(window_cx, |panel, cx| {
            panel.set_host_context(
                ReplayHostContext {
                    source: Source::Replay,
                    replay_session_active: true,
                    source_generation: Some(1),
                    export_directory: PathBuf::from("/exports"),
                    recording_active: false,
                    ..Default::default()
                },
                cx,
            );
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        panel.read_with(window_cx, |panel, _| {
            assert_eq!(panel.rerun_unavailable_reason(), None);
            assert!(panel.native_job_enabled());
            assert!(panel.rerun_hint_text().is_some());
        });
        assert!(window_cx.debug_bounds("replay-rerun-unavailable").is_none());
        let _ = std::fs::remove_file(source);
        let _ = std::fs::remove_dir_all(viewer_root);
    }

    #[test]
    fn non_responsive_request_times_out_and_releases_playback_filter_and_export_controls() {
        let mut controller = controller();
        let request_id = controller.request_seek(220).unwrap();
        let request = dispatched_request(&mut controller);
        assert_eq!(request.request_id, request_id);
        assert!(!controller.can_edit_filters());
        assert!(controller.pending_request().is_some());
        assert_eq!(
            controller.request_playback(true),
            Err(ReplayControllerError::RequestPending)
        );

        let deadline = controller.request_deadline().unwrap();
        assert!(!controller.expire_request_at(deadline - Duration::from_millis(1)));
        assert!(controller.pending_request().is_some());
        assert!(controller.expire_request_at(deadline));

        assert!(controller.pending_request().is_none());
        assert!(controller.can_edit_filters());
        assert!(controller.last_message().unwrap().contains("abandoned"));
        assert!(matches!(
            controller.request,
            ReplayRequestState::TimedOut { .. }
        ));
        let (timed_out, message) = controller.request.terminal().unwrap();
        assert_eq!(timed_out.request_id, request_id);
        assert!(message.contains("abandoned"));
        assert!(!controller.receive_result(ReplayAnalysisResult {
            generation: request.generation,
            request_id,
            outcome: ReplayAnalysisOutcome::Applied {
                snapshot: snapshot(),
                temporal_state_reset: true,
            },
        }));

        let retry = controller.request_playback(true).unwrap();
        let retried = dispatched_request(&mut controller);
        assert_eq!(retried.request_id, retry);
        assert!(matches!(
            controller.request,
            ReplayRequestState::Awaiting(_)
        ));
    }

    #[test]
    fn request_taken_without_a_dispatcher_times_out_instead_of_blocking_forever() {
        let mut controller = controller();
        let request_id = controller.request_seek(150).unwrap();
        let now = Instant::now();
        let taken = controller.take_requests_at(now);
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].request_id, request_id);
        assert!(controller.pending_request().is_some());
        assert!(!controller.can_edit_filters());
        assert!(
            !controller
                .expire_request_at(now + REQUEST_DISPATCH_DEADLINE - Duration::from_millis(1))
        );
        assert!(controller.expire_request_at(now + REQUEST_DISPATCH_DEADLINE));

        assert!(controller.pending_request().is_none());
        assert!(controller.can_edit_filters());
        assert!(controller.last_message().unwrap().contains("abandoned"));
        assert!(controller.request_playback(false).is_ok());
    }

    #[test]
    fn dispatcher_start_failure_is_a_visible_failed_request_with_immediate_retry() {
        let mut controller = controller();
        let request_id = controller.request_seek(220).unwrap();
        let request = controller.take_requests().pop().unwrap();
        assert!(controller.reject_queued_request(
            request.generation,
            request_id,
            "worker pipe unavailable".into(),
        ));

        assert!(controller.pending_request().is_none());
        assert!(controller.can_edit_filters());
        assert!(controller.last_message().unwrap().contains("not delivered"));
        assert!(matches!(
            controller.request,
            ReplayRequestState::Failed { .. }
        ));
        let (failed, message) = controller.request.terminal().unwrap();
        assert_eq!(failed.request_id, request_id);
        assert!(message.contains("not delivered"));
        assert!(controller.request_playback(false).is_ok());
    }

    #[test]
    fn terminal_host_change_clears_an_awaiting_export_cancel_and_allows_a_fresh_session() {
        let mut controller = controller();
        let mut selected = snapshot();
        selected.timeline.playback =
            PlaybackSelection::Committed(SensorTimeRange::new(130, 190).unwrap());
        controller
            .accept_timeline(ReplaySessionGeneration(3), selected)
            .unwrap();
        controller
            .request_export_clip(ClipExportMode::OriginalEvents)
            .unwrap();
        dispatched_request(&mut controller);
        controller.request_cancel_export().unwrap();
        assert!(controller.export_cancel_requested());
        assert_eq!(controller.take_export_cancel_requests().len(), 1);
        assert!(controller.export_cancel_requested());

        controller.set_host_context(ReplayHostContext {
            source: Source::Camera,
            live_session_active: true,
            live_recording_active: false,
            replay_session_active: false,
            source_generation: None,
            replay_analysis_error: None,
            replay_completed: false,
            export_directory: PathBuf::from("/exports"),
            recording_active: false,
        });

        assert!(controller.pending_request().is_none());
        assert!(!controller.export_cancel_requested());
        assert!(controller.export_progress().is_none());
        assert!(controller.last_message().is_none());
        assert!(matches!(controller.request, ReplayRequestState::Idle));
        assert!(controller.snapshot().is_none());
        assert_eq!(controller.gate(), ReplayTransportGate::ReplayOnly);

        controller.set_host_context(ReplayHostContext {
            source: Source::Replay,
            live_session_active: false,
            live_recording_active: false,
            replay_session_active: true,
            source_generation: Some(2),
            replay_analysis_error: None,
            replay_completed: false,
            export_directory: PathBuf::from("/exports"),
            recording_active: false,
        });
        assert!(
            controller
                .accept_timeline_for_source(2, ReplaySessionGeneration(5), snapshot())
                .unwrap()
        );
        assert!(controller.request_playback(true).is_ok());
    }

    #[test]
    fn unacknowledged_export_cancel_times_out_and_allows_a_retry() {
        let mut controller = controller();
        let mut selected = snapshot();
        selected.timeline.playback =
            PlaybackSelection::Committed(SensorTimeRange::new(130, 190).unwrap());
        controller
            .accept_timeline(ReplaySessionGeneration(3), selected)
            .unwrap();
        controller
            .request_export_clip(ClipExportMode::OriginalEvents)
            .unwrap();
        dispatched_request(&mut controller);
        controller.request_cancel_export().unwrap();

        let now = Instant::now();
        assert_eq!(controller.take_export_cancel_requests_at(now).len(), 1);
        assert!(controller.export_cancel_requested());
        assert_eq!(
            controller.request_deadline(),
            Some(now + REQUEST_CANCEL_DEADLINE)
        );
        assert!(
            !controller.expire_request_at(now + REQUEST_CANCEL_DEADLINE - Duration::from_millis(1))
        );
        assert!(controller.expire_request_at(now + REQUEST_CANCEL_DEADLINE));

        assert!(!controller.export_cancel_requested());
        assert!(controller.can_cancel_export());
        assert!(
            controller
                .last_message()
                .unwrap()
                .contains("not acknowledged")
        );
        controller.request_cancel_export().unwrap();
        assert!(controller.export_cancel_requested());
    }

    #[test]
    fn replay_timecode_parser_accepts_clock_and_bare_seconds() {
        let short = SensorTimeBounds::new(100, 200_100).unwrap();
        assert_eq!(parse_replay_timecode("0", short), Ok(100));
        assert_eq!(parse_replay_timecode("0.100", short), Ok(100_100));
        assert_eq!(parse_replay_timecode("00:00.150", short), Ok(150_100));
        assert_eq!(parse_replay_timecode("00:00.200", short), Ok(200_100));
        assert_eq!(parse_replay_timecode(" 00:00.001 ", short), Ok(1_100));
        let long = SensorTimeBounds::new(0, 4_000_000_000).unwrap();
        assert_eq!(parse_replay_timecode("1:02.5", long), Ok(62_500_000));
        assert_eq!(
            parse_replay_timecode("01:02:03.004", long),
            Ok(3_723_004_000)
        );
        assert_eq!(parse_replay_timecode("90", long), Ok(90_000_000));
        assert_eq!(parse_replay_timecode("0.000001", long), Ok(1));
    }

    #[test]
    fn replay_timecode_parser_rejects_malformed_negative_and_out_of_range() {
        let bounds = SensorTimeBounds::new(100, 300).unwrap();
        assert_eq!(
            parse_replay_timecode("", bounds),
            Err(TimecodeParseError::Empty)
        );
        assert_eq!(
            parse_replay_timecode("   ", bounds),
            Err(TimecodeParseError::Empty)
        );
        assert_eq!(
            parse_replay_timecode("-0.5", bounds),
            Err(TimecodeParseError::Negative)
        );
        for malformed in ["abc", "1:2:3:4", "1::2", "1.", ".5", "1.2.3", "1e3", "+1"] {
            assert_eq!(
                parse_replay_timecode(malformed, bounds),
                Err(TimecodeParseError::Malformed),
                "{malformed}"
            );
        }
        assert_eq!(
            parse_replay_timecode("1.1234567", bounds),
            Err(TimecodeParseError::FractionPrecision)
        );
        assert_eq!(
            parse_replay_timecode("1:60", bounds),
            Err(TimecodeParseError::ComponentRange)
        );
        assert_eq!(
            parse_replay_timecode("00:61.000", bounds),
            Err(TimecodeParseError::ComponentRange)
        );
        assert_eq!(
            parse_replay_timecode("00:00.201", bounds),
            Err(TimecodeParseError::OutOfRange)
        );
        assert_eq!(
            parse_replay_timecode("200.001", bounds),
            Err(TimecodeParseError::OutOfRange)
        );
    }

    #[test]
    fn trackpad_scroll_converts_axes_and_clamps_to_the_recording() {
        let bounds = SensorTimeBounds::new(1_000, 2_000).unwrap();
        assert_eq!(
            scroll_scrub_target_us(
                ScrubScrollDelta::Pixels { x: 50.0, y: 0.0 },
                500.0,
                bounds,
                1_500
            ),
            Some(1_600)
        );
        assert_eq!(
            scroll_scrub_target_us(
                ScrubScrollDelta::Pixels { x: -50.0, y: 0.0 },
                500.0,
                bounds,
                1_500
            ),
            Some(1_400)
        );
        assert_eq!(
            scroll_scrub_target_us(
                ScrubScrollDelta::Pixels { x: 0.0, y: 50.0 },
                500.0,
                bounds,
                1_500
            ),
            Some(1_400)
        );
        assert_eq!(
            scroll_scrub_target_us(
                ScrubScrollDelta::Pixels { x: 0.0, y: -50.0 },
                500.0,
                bounds,
                1_500
            ),
            Some(1_600)
        );
        assert_eq!(
            scroll_scrub_target_us(
                ScrubScrollDelta::Lines { x: 1.0, y: 0.0 },
                480.0,
                bounds,
                1_500
            ),
            Some(1_550)
        );
        assert_eq!(
            scroll_scrub_target_us(
                ScrubScrollDelta::Pixels {
                    x: 100_000.0,
                    y: 0.0
                },
                500.0,
                bounds,
                1_900
            ),
            Some(2_000)
        );
        assert_eq!(
            scroll_scrub_target_us(
                ScrubScrollDelta::Pixels {
                    x: -100_000.0,
                    y: 0.0
                },
                500.0,
                bounds,
                1_100
            ),
            Some(1_000)
        );
        assert_eq!(
            scroll_scrub_target_us(
                ScrubScrollDelta::Pixels { x: 0.0, y: 0.0 },
                500.0,
                bounds,
                1_500
            ),
            None
        );
        assert_eq!(
            scroll_scrub_target_us(
                ScrubScrollDelta::Pixels {
                    x: f32::NAN,
                    y: 0.0
                },
                500.0,
                bounds,
                1_500
            ),
            None
        );
        assert_eq!(
            scroll_scrub_target_us(
                ScrubScrollDelta::Pixels { x: 1.0, y: 0.0 },
                0.0,
                bounds,
                1_500
            ),
            None
        );
    }

    #[test]
    fn scroll_seek_coalescer_keeps_only_the_latest_target_until_settlement() {
        let mut coalescer = ScrollSeekCoalescer::default();
        assert_eq!(coalescer.base_target_us(500), 500);
        coalescer.retain(600);
        assert_eq!(coalescer.base_target_us(500), 600);
        assert_eq!(coalescer.dispatch_ready(false, 500), Some(600));
        coalescer.mark_dispatched(600);
        assert_eq!(coalescer.base_target_us(500), 600);
        coalescer.retain(700);
        coalescer.retain(800);
        assert_eq!(coalescer.base_target_us(500), 800);
        assert_eq!(coalescer.dispatch_ready(false, 500), None);
        coalescer.settle();
        assert_eq!(coalescer.dispatch_ready(false, 600), Some(800));
        coalescer.mark_dispatched(800);
        coalescer.settle();
        assert_eq!(coalescer.dispatch_ready(false, 800), None);

        let mut retry = ScrollSeekCoalescer::default();
        retry.retain(300);
        let target = retry.dispatch_ready(false, 200).unwrap();
        retry.requeue(target);
        assert_eq!(retry.dispatch_ready(false, 200), Some(300));
    }

    #[test]
    fn replay_transport_labels_pair_icons_with_short_text() {
        assert_eq!(PlaybackIntent::for_state(false, 0, 100).text(), "▶ Play");
        assert_eq!(PlaybackIntent::for_state(true, 50, 100).text(), "⏸ Pause");
        assert_eq!(
            PlaybackIntent::for_state(false, 100, 100).text(),
            "↻ Play Again"
        );
        assert_eq!(
            PlaybackIntent::for_state(true, 100, 100).text(),
            "↻ Play Again"
        );
        assert!(PlaybackIntent::PlayAgain.requests_playback());
        assert!(!PlaybackIntent::Pause.requests_playback());
        assert_eq!(STEP_BACK_LABEL, "⏮ Back");
        assert_eq!(STEP_FORWARD_LABEL, "Forward ⏭");
        assert_eq!(speed_menu_label("1x"), "1x ▾");
    }

    #[test]
    fn play_again_tracks_the_displayed_cursor_before_the_snapshot_catches_up() {
        let mut controller = playing_controller(MAX_PLAYBACK_RATE);
        let anchor = Instant::now() - Duration::from_secs(1);
        controller.reset_playback_cursor_at(anchor);
        assert!(controller.snapshot().is_some_and(|snapshot| {
            snapshot.timeline.playing
                && snapshot.timeline.cursor_us
                    < snapshot.timeline.sensor_time_range.end_us_inclusive
        }));
        assert_eq!(
            controller.playback_intent_at(anchor + Duration::from_secs(1)),
            Some(PlaybackIntent::PlayAgain)
        );
    }

    #[gpui::test]
    async fn play_again_after_the_displayed_cursor_reaches_the_end_requests_restart(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        panel.update(window_cx, |panel, cx| {
            let mut controller = playing_controller(MAX_PLAYBACK_RATE);
            controller.reset_playback_cursor_at(Instant::now() - Duration::from_secs(1));
            panel.controller = controller;
            cx.notify();
        });
        panel.update(window_cx, |panel, cx| {
            assert_eq!(
                panel.controller.playback_intent(),
                Some(PlaybackIntent::PlayAgain)
            );
            panel.activate(PanelAction::TogglePlayback, cx);
        });
        panel.update(window_cx, |panel, _| {
            let requests = panel.controller.take_requests();
            assert_eq!(requests.len(), 1);
            assert!(matches!(
                requests[0].operation,
                ReplayOperation::SetPlayback { playing: true }
            ));
        });
    }

    #[gpui::test]
    async fn mounted_timecode_edit_submits_a_seek_and_keeps_the_duration_visible(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        window_cx.simulate_resize(gpui::size(px(1024.), px(768.)));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            let timeline = &mut panel.controller.connected.as_mut().unwrap().1.timeline;
            timeline.sensor_time_range = SensorTimeBounds::new(1_000_000, 3_000_000).unwrap();
            timeline.cursor_us = 1_500_000;
            timeline.previous_step_target_us = Some(1_400_000);
            timeline.next_step_target_us = Some(1_600_000);
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let bounds = window_cx.debug_bounds("replay-current-time").unwrap();
        window_cx.simulate_mouse_move(bounds.center(), None, gpui::Modifiers::default());
        window_cx.simulate_mouse_down(
            bounds.center(),
            MouseButton::Left,
            gpui::Modifiers::default(),
        );
        window_cx.simulate_mouse_up(
            bounds.center(),
            MouseButton::Left,
            gpui::Modifiers::default(),
        );
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        panel.read_with(window_cx, |panel, cx| {
            let session = panel.time_edit.as_ref().expect("time editor opens");
            assert_eq!(
                session.input.read(cx).text(),
                "00:00.500000",
                "the editor starts from the live cursor"
            );
        });
        assert!(window_cx.debug_bounds("replay-time-edit").is_some());
        assert!(window_cx.debug_bounds("replay-current-time").is_none());
        assert!(window_cx.debug_bounds("replay-duration").is_some());
        panel.update(window_cx, |panel, cx| {
            let input = panel.time_edit.as_ref().unwrap().input.clone();
            input.update(cx, |input, cx| input.set_text("00:01.250", cx));
        });
        window_cx.simulate_keystrokes("enter");
        window_cx.run_until_parked();
        panel.update(window_cx, |panel, _| {
            assert!(panel.time_edit.is_none());
            let requests = panel.controller.take_requests();
            assert_eq!(requests.len(), 1);
            assert_eq!(
                requests[0].operation,
                ReplayOperation::Seek {
                    sensor_time_us: 2_250_000,
                    reset_temporal_state: true,
                }
            );
        });
    }

    #[gpui::test]
    async fn mounted_timecode_edit_rejects_invalid_values_and_cancels_without_seeking(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        window_cx.simulate_resize(gpui::size(px(1024.), px(768.)));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            let timeline = &mut panel.controller.connected.as_mut().unwrap().1.timeline;
            timeline.sensor_time_range = SensorTimeBounds::new(1_000_000, 3_000_000).unwrap();
            timeline.cursor_us = 1_500_000;
            timeline.previous_step_target_us = Some(1_400_000);
            timeline.next_step_target_us = Some(1_600_000);
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let bounds = window_cx.debug_bounds("replay-current-time").unwrap();
        window_cx.simulate_mouse_move(bounds.center(), None, gpui::Modifiers::default());
        window_cx.simulate_mouse_down(
            bounds.center(),
            MouseButton::Left,
            gpui::Modifiers::default(),
        );
        window_cx.simulate_mouse_up(
            bounds.center(),
            MouseButton::Left,
            gpui::Modifiers::default(),
        );
        window_cx.update(|window, app| window.draw(app).clear(app));
        panel.update(window_cx, |panel, cx| {
            let input = panel.time_edit.as_ref().unwrap().input.clone();
            input.update(cx, |input, cx| input.set_text("bogus", cx));
        });
        window_cx.simulate_keystrokes("enter");
        window_cx.run_until_parked();
        panel.update(window_cx, |panel, _| {
            let session = panel
                .time_edit
                .as_ref()
                .expect("invalid time stays editable");
            assert!(
                session
                    .error
                    .as_deref()
                    .is_some_and(|error| error.contains("[[HH:]MM:]SS"))
            );
            assert!(panel.controller.pending_request().is_none());
        });
        panel.update(window_cx, |panel, cx| {
            let input = panel.time_edit.as_ref().unwrap().input.clone();
            input.update(cx, |input, cx| input.set_text("00:02.001", cx));
        });
        window_cx.simulate_keystrokes("enter");
        window_cx.run_until_parked();
        panel.update(window_cx, |panel, _| {
            let session = panel
                .time_edit
                .as_ref()
                .expect("out-of-range time stays editable");
            assert_eq!(
                session.error.as_deref(),
                Some("Choose a time inside this recording.")
            );
            assert!(panel.controller.pending_request().is_none());
        });
        window_cx.simulate_keystrokes("escape");
        window_cx.run_until_parked();
        panel.update(window_cx, |panel, _| {
            assert!(panel.time_edit.is_none());
            assert!(panel.controller.take_requests().is_empty());
        });
    }

    #[gpui::test]
    async fn mounted_timeline_scroll_coalesces_to_the_latest_target(cx: &mut TestAppContext) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        window_cx.simulate_resize(gpui::size(px(1024.), px(768.)));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            cx.notify();
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        let track = window_cx.debug_bounds("replay-timeline-scrubber").unwrap();
        window_cx.simulate_mouse_move(track.center(), None, gpui::Modifiers::default());
        window_cx.simulate_event(ScrollEvent {
            position: track.center(),
            delta: ScrollDelta::Pixels(gpui::point(px(50.), px(0.))),
            modifiers: Default::default(),
            touch_phase: gpui::TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        window_cx.run_until_parked();
        let first = panel.update(window_cx, |panel, _| {
            let requests = panel.controller.take_requests();
            assert_eq!(requests.len(), 1);
            requests.into_iter().next().unwrap()
        });
        let first_target = match first.operation {
            ReplayOperation::Seek { sensor_time_us, .. } => sensor_time_us,
            _ => panic!("trackpad scrolling must request a seek"),
        };
        assert!(
            (200..=300).contains(&first_target),
            "scroll delta stays inside the recording: {first_target}"
        );
        panel.update(window_cx, |panel, cx| {
            assert!(
                panel
                    .controller
                    .mark_dispatched(first.generation, first.request_id)
            );
            panel.scroll_seek.retain(280);
            panel.scroll_seek.retain(300);
            panel.scrub_by_scroll(
                &ScrollEvent {
                    position: track.center(),
                    delta: ScrollDelta::Pixels(gpui::point(px(0.), px(0.))),
                    modifiers: Default::default(),
                    touch_phase: gpui::TouchPhase::Moved,
                    source: gpui::ScrollSource::Pointer,
                },
                cx,
            );
            assert!(panel.controller.take_requests().is_empty());
        });
        panel.update(window_cx, |panel, cx| {
            let mut applied = snapshot();
            applied.timeline.cursor_us = first_target;
            applied.timeline.previous_step_target_us =
                (first_target > 100).then_some(first_target - 1);
            applied.timeline.next_step_target_us = (first_target < 300).then_some(first_target + 1);
            assert!(panel.receive_result(
                ReplayAnalysisResult {
                    generation: first.generation,
                    request_id: first.request_id,
                    outcome: ReplayAnalysisOutcome::Applied {
                        snapshot: applied,
                        temporal_state_reset: true,
                    },
                },
                cx,
            ));
            let requests = panel.controller.take_requests();
            assert_eq!(requests.len(), 1);
            assert_eq!(
                requests[0].operation,
                ReplayOperation::Seek {
                    sensor_time_us: 300,
                    reset_temporal_state: true,
                }
            );
        });
    }

    #[gpui::test]
    async fn timed_out_request_surfaces_a_visible_retry_message_in_the_panel(
        cx: &mut TestAppContext,
    ) {
        let (panel, window_cx) = cx.add_window_view(|_, cx| ReplayAnalysisPanel::new(cx));
        panel.update(window_cx, |panel, cx| {
            panel.controller = controller();
            panel.controller.request_seek(220).unwrap();
            let request = panel.take_requests().pop().unwrap();
            assert!(
                panel
                    .controller
                    .mark_dispatched(request.generation, request.request_id)
            );
            let deadline = panel.controller.request_deadline().unwrap();
            assert!(panel.expire_request_at(deadline, cx));
        });
        panel.read_with(window_cx, |panel, _| {
            assert!(panel.controller.pending_request().is_none());
            assert!(panel.controller.can_edit_filters());
            let status = panel.gate_text();
            assert!(status.contains("abandoned"), "{status}");
        });
        window_cx.update(|window, app| window.draw(app).clear(app));
        window_cx.run_until_parked();
        assert!(window_cx.debug_bounds("replay-status").is_some());
    }

    #[test]
    fn looping_cursor_wraps_within_selected_range_and_reanchors_on_frame_wrap() {
        let mut controller = playing_controller(1.0);
        let mut looping = snapshot();
        looping.timeline.playing = true;
        looping.timeline.playback_loop = true;
        looping.timeline.cursor_us = 150;
        looping.timeline.previous_step_target_us = Some(140);
        looping.timeline.next_step_target_us = Some(160);
        looping.timeline.playback =
            PlaybackSelection::Committed(SensorTimeRange::new(150, 200).unwrap());
        assert!(
            controller
                .accept_timeline(ReplaySessionGeneration(4), looping)
                .unwrap()
        );
        let anchor = Instant::now();
        controller.reset_playback_cursor_at(anchor);
        assert_eq!(
            controller.displayed_cursor_us_at(anchor + Duration::from_micros(25)),
            Some(175)
        );
        assert_eq!(
            controller.displayed_cursor_us_at(anchor + Duration::from_micros(60)),
            Some(160)
        );
        assert!(controller.cursor_animation_active_at(anchor + Duration::from_secs(5)));
        assert_eq!(
            controller.playback_intent_at(anchor + Duration::from_secs(5)),
            Some(PlaybackIntent::Pause)
        );

        assert!(controller.preview_frame_painted(1, 195));
        assert!(controller.preview_frame_painted(2, 152));
        assert_eq!(
            controller
                .playback_cursor_clock
                .unwrap()
                .anchor_sensor_time_us,
            152
        );
    }

    #[test]
    fn playback_loop_toggle_queues_behind_an_inflight_range_request() {
        let mut controller = playing_controller(1.0);
        let range = SensorTimeRange::new(120, 180).unwrap();
        let range_id = controller.request_set_range(range).unwrap();
        let range_request = dispatched_request(&mut controller);
        assert_eq!(range_request.request_id, range_id);

        assert_eq!(controller.request_set_playback_loop(true), Ok(None));
        assert_eq!(controller.effective_playback_loop(), Some(true));
        assert!(controller.take_requests().is_empty());

        let mut after_range = snapshot();
        after_range.timeline.playing = true;
        after_range.timeline.cursor_us = 120;
        after_range.timeline.previous_step_target_us = Some(110);
        after_range.timeline.next_step_target_us = Some(130);
        after_range.timeline.playback = PlaybackSelection::Committed(range);
        assert!(applied(&mut controller, &range_request, after_range));

        let loop_request = dispatched_request(&mut controller);
        assert_eq!(
            loop_request.operation,
            ReplayOperation::SetPlaybackLoop { enabled: true }
        );
        let mut after_loop = snapshot();
        after_loop.timeline.playing = true;
        after_loop.timeline.playback_loop = true;
        after_loop.timeline.cursor_us = 120;
        after_loop.timeline.previous_step_target_us = Some(110);
        after_loop.timeline.next_step_target_us = Some(130);
        after_loop.timeline.playback = PlaybackSelection::Committed(range);
        assert!(applied(&mut controller, &loop_request, after_loop));
        assert_eq!(controller.effective_playback_loop(), Some(true));
    }

    #[test]
    fn range_drag_move_clamps_to_nonzero_recording_start() {
        let bounds = SensorTimeBounds::new(772_168_002, 782_143_998).unwrap();
        let original = SensorTimeRange::new(773_000_000, 775_000_000).unwrap();
        let moved = RangeDrag {
            mode: RangeDragMode::Move,
            anchor_us: 774_000_000,
            current_us: 772_168_002,
            original: Some(original),
        };
        let range = moved.range(bounds).expect("clamped range");
        assert_eq!(range.start_us, bounds.start_us);
        assert!(bounds.includes(range));
    }
}
