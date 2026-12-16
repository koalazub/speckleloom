use super::model::{ReplayControllerError, SENSOR_TIME_END_EXCLUSIVE_MAX};
use crate::selection::{SelectionState, normalized_pair};
use crate::ui_design::{self, DurationInput};
use std::time::Instant;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct TimelineTrackGeometry {
    pub(super) left: f32,
    pub(super) width: f32,
}

impl TimelineTrackGeometry {
    pub(super) fn fraction(self, x: f32) -> Result<f32, ReplayControllerError> {
        if !self.left.is_finite() || !self.width.is_finite() || self.width <= 0.0 || !x.is_finite()
        {
            return Err(ReplayControllerError::InvalidParameters(
                "The replay timeline has no usable layout bounds.".into(),
            ));
        }
        Ok(((x - self.left) / self.width).clamp(0.0, 1.0))
    }
}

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
pub(super) enum RangeDragMode {
    New,
    MoveIn,
    MoveOut,
    Move,
}

#[derive(Clone, Copy, Debug)]
enum RangeDragGesture {
    Select,
    ResizeIn { original: SensorTimeRange },
    ResizeOut { original: SensorTimeRange },
    Move { original: SensorTimeRange },
}

#[derive(Clone, Copy, Debug)]
pub(super) struct RangeDrag {
    gesture: RangeDragGesture,
    pub(super) selection: SelectionState<u64, SensorTimeRange>,
}

impl RangeDrag {
    pub(super) fn new(
        mode: RangeDragMode,
        at_us: u64,
        original: Option<SensorTimeRange>,
    ) -> Option<Self> {
        let gesture = match (mode, original) {
            (RangeDragMode::New, _) => RangeDragGesture::Select,
            (RangeDragMode::MoveIn, Some(original)) => RangeDragGesture::ResizeIn { original },
            (RangeDragMode::MoveOut, Some(original)) => RangeDragGesture::ResizeOut { original },
            (RangeDragMode::Move, Some(original)) => RangeDragGesture::Move { original },
            (RangeDragMode::MoveIn | RangeDragMode::MoveOut | RangeDragMode::Move, None) => {
                return None;
            }
        };
        let mut selection = SelectionState::Empty;
        selection.begin(at_us);
        Some(Self { gesture, selection })
    }

    pub(super) fn range(self, bounds: SensorTimeBounds) -> Option<SensorTimeRange> {
        let (anchor_us, current_us) = self.selection.draft()?;
        let last = u128::from(bounds.end_us_inclusive);
        let (start, end_inclusive) = match self.gesture {
            RangeDragGesture::Select => {
                let (low, high) = normalized_pair(anchor_us, current_us);
                (u128::from(low), u128::from(high))
            }
            RangeDragGesture::ResizeIn { original } => {
                let end_inclusive = original.end_us_exclusive.checked_sub(1)?;
                (u128::from(current_us).min(end_inclusive), end_inclusive)
            }
            RangeDragGesture::ResizeOut { original } => {
                let start_us = u128::from(original.start_us);
                (start_us, u128::from(current_us).max(start_us).min(last))
            }
            RangeDragGesture::Move { original } => {
                let start_original = u128::from(original.start_us);
                let span = original.end_us_exclusive.checked_sub(start_original)?;
                let delta = i128::from(current_us) - i128::from(anchor_us);
                let minimum_start = i128::from(bounds.start_us);
                let maximum_start = (last + 1 - span) as i128;
                let start = (i128::from(original.start_us) + delta)
                    .clamp(minimum_start, maximum_start.max(minimum_start))
                    as u128;
                (start, start.checked_add(span)?.checked_sub(1)?)
            }
        };
        if end_inclusive < start
            || (matches!(self.gesture, RangeDragGesture::Select) && end_inclusive == start)
        {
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
pub(super) enum TimecodeParseError {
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

pub(super) fn parse_replay_timecode(
    text: &str,
    bounds: SensorTimeBounds,
) -> Result<u64, TimecodeParseError> {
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

pub(super) fn format_editable_timecode(elapsed_us: u128) -> String {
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
pub(super) enum ScrubScrollDelta {
    Pixels { x: f32, y: f32 },
    Lines { x: f32, y: f32 },
}

pub(super) fn scroll_scrub_fraction(delta: ScrubScrollDelta, track_width_px: f32) -> Option<f32> {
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

pub(super) fn scroll_scrub_target_us(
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
pub(super) struct ScrollSeekCoalescer {
    pub(super) in_flight_target_us: Option<u64>,
    pub(super) latest_target_us: Option<u64>,
}

impl ScrollSeekCoalescer {
    pub(super) fn base_target_us(&self, cursor_us: u64) -> u64 {
        self.latest_target_us
            .or(self.in_flight_target_us)
            .unwrap_or(cursor_us)
    }

    pub(super) fn retain(&mut self, target_us: u64) {
        self.latest_target_us = Some(target_us);
    }

    pub(super) fn dispatch_ready(
        &mut self,
        request_in_flight: bool,
        cursor_us: u64,
    ) -> Option<u64> {
        if request_in_flight || self.in_flight_target_us.is_some() {
            return None;
        }
        let target_us = self.latest_target_us.take()?;
        (target_us != cursor_us).then_some(target_us)
    }

    pub(super) fn mark_dispatched(&mut self, target_us: u64) {
        self.in_flight_target_us = Some(target_us);
    }

    pub(super) fn requeue(&mut self, target_us: u64) {
        self.latest_target_us = Some(target_us);
    }

    pub(super) fn settle(&mut self) {
        self.in_flight_target_us = None;
    }

    pub(super) fn clear(&mut self) {
        self.in_flight_target_us = None;
        self.latest_target_us = None;
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PlaybackCursorClock {
    pub(super) anchor_sensor_time_us: u64,
    pub(super) anchored_at: Instant,
    pub(super) rate: f64,
}

impl PlaybackCursorClock {
    pub(super) fn cursor_us(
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

pub(super) fn format_duration_us(micros: u128) -> String {
    ui_design::format_duration(Some(DurationInput::Microseconds(micros)))
}

pub(super) fn format_range(range: SensorTimeRange) -> String {
    format!(
        "[{}, {}) · length {}",
        format_duration_us(u128::from(range.start_us)),
        format_duration_us(range.end_us_exclusive),
        format_duration_us(
            range
                .end_us_exclusive
                .saturating_sub(u128::from(range.start_us))
        )
    )
}

pub(super) fn format_relative_time(elapsed_us: u128) -> String {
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

pub(super) fn format_bounds(bounds: SensorTimeBounds) -> String {
    format!(
        "{} – {} inclusive · span {}",
        format_duration_us(u128::from(bounds.start_us)),
        format_duration_us(u128::from(bounds.end_us_inclusive)),
        format_duration_us(bounds.span_us())
    )
}
