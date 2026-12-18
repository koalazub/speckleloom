use std::sync::Arc;

use rune::{
    Cx, Drag, El, Key, KeyEvent, Phase, Shape, Tx, WheelEvent, canvas_with, col, row, text,
};

use crate::rune_app::state::AppState;
use crate::rune_ui::tokens::{SPACE_SM_REM, SPACE_XS_REM};
use crate::rune_ui::{Palette, rem_size_for_width};

use super::error::PlotError;
use super::math::{
    MAX_PLOT_BUCKETS, PlotRect, TimeSpan, clamp_f32, clamp_f64, clamp_u64, clamp_unit,
    sanitize_dimension, sanitize_rem,
};
use super::style::{
    HAIRLINE_REM, PLOT_SURFACE_RADIUS_REM, REPLAY_ACTIVITY_BAR_MAX_HEIGHT_REM, SPARKLINE_GAP_REM,
    TIMELINE_CURSOR_WIDTH_REM, TIMELINE_PLOT_PAD_REM, TIMELINE_RANGE_HANDLE_WIDTH_REM,
    TIMELINE_TRACK_HEIGHT_REM, push_rect, push_rounded_rect, surface_shape,
};

pub const MAX_TIMELINE_ACTIVITY_BINS: usize = MAX_PLOT_BUCKETS;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SensorBounds {
    pub start_us: u64,
    pub end_us_inclusive: u64,
}

impl SensorBounds {
    pub fn new(start_us: u64, end_us_inclusive: u64) -> Result<Self, PlotError> {
        if start_us > end_us_inclusive {
            return Err(PlotError::EmptyRange);
        }
        Ok(Self {
            start_us,
            end_us_inclusive,
        })
    }

    pub fn span_us(&self) -> u64 {
        self.end_us_inclusive.saturating_sub(self.start_us)
    }

    pub fn contains(&self, time_us: u64) -> bool {
        time_us >= self.start_us && time_us <= self.end_us_inclusive
    }

    pub fn clamp_time(&self, time_us: u64) -> u64 {
        clamp_u64(time_us, self.start_us, self.end_us_inclusive)
    }

    pub fn elapsed_us(&self, time_us: u64) -> u64 {
        time_us.saturating_sub(self.start_us)
    }

    pub fn fraction_for_time(&self, time_us: u64) -> f32 {
        if self.end_us_inclusive <= self.start_us {
            return 0.0;
        }
        let elapsed = time_us.saturating_sub(self.start_us) as f64;
        let span = self.span_us() as f64;
        clamp_unit((elapsed / span) as f32)
    }

    pub fn time_at_fraction(&self, fraction: f32) -> Option<u64> {
        if self.end_us_inclusive < self.start_us {
            return None;
        }
        if self.end_us_inclusive == self.start_us {
            return Some(self.start_us);
        }
        let fraction = f64::from(clamp_unit(fraction));
        let offset = (fraction * self.span_us() as f64).round();
        let offset = if offset.is_finite() && offset > 0.0 {
            offset.min(self.span_us() as f64) as u64
        } else {
            0
        };
        Some(
            self.start_us
                .saturating_add(offset)
                .min(self.end_us_inclusive),
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TimelineActivityBuffer {
    on: Vec<u32>,
    off: Vec<u32>,
    maximum: u32,
}

impl TimelineActivityBuffer {
    pub fn from_bins(on: &[u32], off: &[u32]) -> Self {
        let length = on.len().min(off.len());
        if length == 0 {
            return Self::default();
        }
        if length <= MAX_TIMELINE_ACTIVITY_BINS {
            let mut buffer = Self {
                on: Vec::with_capacity(length),
                off: Vec::with_capacity(length),
                maximum: 0,
            };
            for index in 0..length {
                let on_value = on.get(index).copied().unwrap_or(0);
                let off_value = off.get(index).copied().unwrap_or(0);
                buffer.on.push(on_value);
                buffer.off.push(off_value);
                buffer.maximum = buffer.maximum.max(on_value.max(off_value));
            }
            return buffer;
        }
        let mut buffer = Self {
            on: Vec::with_capacity(MAX_TIMELINE_ACTIVITY_BINS),
            off: Vec::with_capacity(MAX_TIMELINE_ACTIVITY_BINS),
            maximum: 0,
        };
        for out_index in 0..MAX_TIMELINE_ACTIVITY_BINS {
            let start = out_index.saturating_mul(length) / MAX_TIMELINE_ACTIVITY_BINS;
            let end = ((out_index.saturating_add(1)).saturating_mul(length)
                / MAX_TIMELINE_ACTIVITY_BINS)
                .max(start.saturating_add(1))
                .min(length);
            let mut on_max = 0u32;
            let mut off_max = 0u32;
            for index in start..end {
                on_max = on_max.max(on.get(index).copied().unwrap_or(0));
                off_max = off_max.max(off.get(index).copied().unwrap_or(0));
            }
            buffer.on.push(on_max);
            buffer.off.push(off_max);
            buffer.maximum = buffer.maximum.max(on_max.max(off_max));
        }
        buffer
    }

    pub fn len(&self) -> usize {
        self.on
            .len()
            .min(self.off.len())
            .min(MAX_TIMELINE_ACTIVITY_BINS)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn maximum(&self) -> u32 {
        self.maximum
    }

    pub fn bin(&self, index: usize) -> Option<(u32, u32)> {
        if index >= self.len() {
            return None;
        }
        Some((
            self.on.get(index).copied().unwrap_or(0),
            self.off.get(index).copied().unwrap_or(0),
        ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimelineDragMode {
    Scrub,
    SelectRange,
    MoveRange,
    ResizeStart,
    ResizeEnd,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TimelineGesture {
    Idle {
        hover_us: Option<u64>,
    },
    Scrub {
        original_cursor_us: u64,
        current_us: u64,
    },
    Select {
        anchor_us: u64,
        current_us: u64,
    },
    Move {
        original: TimeSpan,
        anchor_us: u64,
        current_us: u64,
    },
    ResizeStart {
        original: TimeSpan,
        current_us: u64,
    },
    ResizeEnd {
        original: TimeSpan,
        current_us: u64,
    },
}

impl Default for TimelineGesture {
    fn default() -> Self {
        Self::Idle { hover_us: None }
    }
}

impl TimelineGesture {
    pub fn hover_us(&self) -> Option<u64> {
        match self {
            Self::Idle { hover_us } => *hover_us,
            Self::Scrub { .. }
            | Self::Select { .. }
            | Self::Move { .. }
            | Self::ResizeStart { .. }
            | Self::ResizeEnd { .. } => None,
        }
    }

    pub fn is_idle(&self) -> bool {
        matches!(self, Self::Idle { .. })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimelineKeyAction {
    StepBackward,
    StepForward,
    JumpStart,
    JumpEnd,
    ClearSelection,
}

impl TimelineKeyAction {
    pub fn from_key_event(event: &KeyEvent) -> Option<Self> {
        match &event.key {
            Key::Left | Key::Down => Some(Self::StepBackward),
            Key::Right | Key::Up => Some(Self::StepForward),
            Key::Home => Some(Self::JumpStart),
            Key::End => Some(Self::JumpEnd),
            Key::Escape => Some(Self::ClearSelection),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TimelineAction {
    PointerDown { x: f32, shift: bool },
    PointerMove { x: f32 },
    PointerUp { x: f32, cancelled: bool },
    Wheel { delta_y: f32 },
    Key(TimelineKeyAction),
    SetCursor { cursor_us: u64 },
    SetSelection { selection: Option<TimeSpan> },
}

#[derive(Clone, Debug, PartialEq)]
pub struct TimelinePlotState {
    pub bounds: SensorBounds,
    pub cursor_us: u64,
    pub selection: Option<TimeSpan>,
    pub gesture: TimelineGesture,
    pub activity: Arc<TimelineActivityBuffer>,
    pub playing: bool,
    pub loop_playback: bool,
    pub revision: u64,
}

impl Default for TimelinePlotState {
    fn default() -> Self {
        Self {
            bounds: SensorBounds::default(),
            cursor_us: 0,
            selection: None,
            gesture: TimelineGesture::Idle { hover_us: None },
            activity: Arc::new(TimelineActivityBuffer::default()),
            playing: false,
            loop_playback: false,
            revision: 0,
        }
    }
}

fn clamp_span(span: TimeSpan, bounds: SensorBounds) -> Option<TimeSpan> {
    if bounds.span_us() == 0 {
        return None;
    }
    let start = bounds.clamp_time(span.start_us.min(span.end_us));
    let end = bounds.clamp_time(span.end_us.max(span.start_us));
    (start < end).then_some(TimeSpan {
        start_us: start,
        end_us: end,
    })
}

fn moved_span(original: TimeSpan, delta_us: i128, bounds: SensorBounds) -> Option<TimeSpan> {
    let span = original.span_us();
    if span == 0 || bounds.span_us() < span {
        return None;
    }
    let minimum_start = i128::from(bounds.start_us);
    let maximum_start = i128::from(bounds.end_us_inclusive.saturating_sub(span));
    let raw_start = i128::from(original.start_us) + delta_us;
    let start = raw_start.clamp(minimum_start, maximum_start) as u64;
    Some(TimeSpan {
        start_us: start,
        end_us: start.saturating_add(span),
    })
}

fn resized_span(
    original: TimeSpan,
    current_us: u64,
    bounds: SensorBounds,
    resize_start: bool,
) -> Option<TimeSpan> {
    if bounds.span_us() == 0 {
        return None;
    }
    let current = bounds.clamp_time(current_us);
    if resize_start {
        if current < original.end_us {
            Some(TimeSpan {
                start_us: current,
                end_us: original.end_us,
            })
        } else if original.end_us > bounds.start_us {
            Some(TimeSpan {
                start_us: original.end_us.saturating_sub(1),
                end_us: original.end_us,
            })
        } else {
            None
        }
    } else if current > original.start_us {
        Some(TimeSpan {
            start_us: original.start_us,
            end_us: current.min(bounds.end_us_inclusive),
        })
    } else if original.start_us < bounds.end_us_inclusive {
        Some(TimeSpan {
            start_us: original.start_us,
            end_us: original.start_us.saturating_add(1),
        })
    } else {
        None
    }
}

impl TimelinePlotState {
    pub fn set_bounds(&mut self, bounds: SensorBounds) -> bool {
        let cursor_us = bounds.clamp_time(self.cursor_us);
        let selection = self.selection.and_then(|span| clamp_span(span, bounds));
        let changed =
            self.bounds != bounds || self.cursor_us != cursor_us || self.selection != selection;
        if changed {
            self.bounds = bounds;
            self.cursor_us = cursor_us;
            self.selection = selection;
            if !matches!(self.gesture, TimelineGesture::Idle { .. }) {
                self.gesture = TimelineGesture::Idle { hover_us: None };
            }
            self.revision = self.revision.wrapping_add(1);
        }
        changed
    }

    pub fn set_activity(&mut self, on: &[u32], off: &[u32]) -> bool {
        let buffer = TimelineActivityBuffer::from_bins(on, off);
        if *self.activity == buffer {
            return false;
        }
        self.activity = Arc::new(buffer);
        self.revision = self.revision.wrapping_add(1);
        true
    }

    pub fn set_cursor(&mut self, cursor_us: u64) -> bool {
        let cursor_us = self.bounds.clamp_time(cursor_us);
        if cursor_us == self.cursor_us {
            return false;
        }
        self.cursor_us = cursor_us;
        self.revision = self.revision.wrapping_add(1);
        true
    }

    pub fn set_selection(&mut self, selection: Option<TimeSpan>) -> bool {
        let selection = selection.and_then(|span| clamp_span(span, self.bounds));
        if selection == self.selection {
            return false;
        }
        self.selection = selection;
        self.revision = self.revision.wrapping_add(1);
        true
    }

    pub fn set_playing(&mut self, playing: bool) -> bool {
        if self.playing == playing {
            return false;
        }
        self.playing = playing;
        true
    }

    pub fn set_loop_playback(&mut self, enabled: bool) -> bool {
        if self.loop_playback == enabled {
            return false;
        }
        self.loop_playback = enabled;
        true
    }

    pub fn fraction_at_x(&self, x: f32, width: f32) -> Option<f32> {
        if !x.is_finite() || !width.is_finite() || width <= 0.0 {
            return None;
        }
        Some(clamp_unit(x / width))
    }

    pub fn time_at_x(&self, x: f32, width: f32) -> Option<u64> {
        let fraction = self.fraction_at_x(x, width)?;
        self.bounds.time_at_fraction(fraction)
    }

    pub fn drag_mode_at(&self, x: f32, width: f32, shift: bool) -> TimelineDragMode {
        let Some(time) = self.time_at_x(x, width) else {
            return TimelineDragMode::Scrub;
        };
        if shift {
            return TimelineDragMode::SelectRange;
        }
        let Some(fraction) = self.fraction_at_x(x, width) else {
            return TimelineDragMode::Scrub;
        };
        if let Some(selection) = self.selection
            && selection.span_us() > 0
        {
            let start_fraction = self.bounds.fraction_for_time(selection.start_us);
            let end_fraction = self.bounds.fraction_for_time(selection.end_us);
            let tolerance = 0.02f32;
            if (fraction - start_fraction).abs() <= tolerance {
                return TimelineDragMode::ResizeStart;
            }
            if (fraction - end_fraction).abs() <= tolerance {
                return TimelineDragMode::ResizeEnd;
            }
            if selection.contains(time) {
                return TimelineDragMode::MoveRange;
            }
        }
        TimelineDragMode::Scrub
    }

    pub fn overlay_selection(&self) -> Option<TimeSpan> {
        match self.gesture {
            TimelineGesture::Select {
                anchor_us,
                current_us,
            } => {
                let span = TimeSpan::normalized(anchor_us, current_us);
                (span.span_us() > 0)
                    .then_some(span)
                    .and_then(|span| clamp_span(span, self.bounds))
            }
            TimelineGesture::Move {
                original,
                anchor_us,
                current_us,
            } => moved_span(
                original,
                i128::from(current_us) - i128::from(anchor_us),
                self.bounds,
            ),
            TimelineGesture::ResizeStart {
                original,
                current_us,
            } => resized_span(original, current_us, self.bounds, true),
            TimelineGesture::ResizeEnd {
                original,
                current_us,
            } => resized_span(original, current_us, self.bounds, false),
            TimelineGesture::Idle { .. } | TimelineGesture::Scrub { .. } => self.selection,
        }
    }

    pub fn apply(&mut self, action: TimelineAction, width: f32) -> bool {
        match action {
            TimelineAction::PointerDown { x, shift } => {
                let Some(time) = self.time_at_x(x, width) else {
                    return false;
                };
                let mode = self.drag_mode_at(x, width, shift);
                match mode {
                    TimelineDragMode::SelectRange => {
                        self.gesture = TimelineGesture::Select {
                            anchor_us: time,
                            current_us: time,
                        };
                    }
                    TimelineDragMode::MoveRange => {
                        if let Some(original) = self.selection {
                            self.gesture = TimelineGesture::Move {
                                original,
                                anchor_us: time,
                                current_us: time,
                            };
                        } else {
                            return false;
                        }
                    }
                    TimelineDragMode::ResizeStart => {
                        if let Some(original) = self.selection {
                            self.gesture = TimelineGesture::ResizeStart {
                                original,
                                current_us: time,
                            };
                        } else {
                            return false;
                        }
                    }
                    TimelineDragMode::ResizeEnd => {
                        if let Some(original) = self.selection {
                            self.gesture = TimelineGesture::ResizeEnd {
                                original,
                                current_us: time,
                            };
                        } else {
                            return false;
                        }
                    }
                    TimelineDragMode::Scrub => {
                        let original_cursor_us = self.cursor_us;
                        self.cursor_us = time;
                        self.gesture = TimelineGesture::Scrub {
                            original_cursor_us,
                            current_us: time,
                        };
                    }
                }
                self.revision = self.revision.wrapping_add(1);
                true
            }
            TimelineAction::PointerMove { x } => {
                let Some(time) = self.time_at_x(x, width) else {
                    return false;
                };
                match self.gesture {
                    TimelineGesture::Idle { hover_us } => {
                        if hover_us == Some(time) {
                            return false;
                        }
                        self.gesture = TimelineGesture::Idle {
                            hover_us: Some(time),
                        };
                        true
                    }
                    TimelineGesture::Scrub {
                        original_cursor_us,
                        current_us,
                    } => {
                        if current_us == time {
                            return false;
                        }
                        self.cursor_us = time;
                        self.gesture = TimelineGesture::Scrub {
                            original_cursor_us,
                            current_us: time,
                        };
                        true
                    }
                    TimelineGesture::Select {
                        anchor_us,
                        current_us,
                    } => {
                        if current_us == time {
                            return false;
                        }
                        self.gesture = TimelineGesture::Select {
                            anchor_us,
                            current_us: time,
                        };
                        true
                    }
                    TimelineGesture::Move {
                        original,
                        anchor_us,
                        current_us,
                    } => {
                        if current_us == time {
                            return false;
                        }
                        self.gesture = TimelineGesture::Move {
                            original,
                            anchor_us,
                            current_us: time,
                        };
                        true
                    }
                    TimelineGesture::ResizeStart {
                        original,
                        current_us,
                    } => {
                        if current_us == time {
                            return false;
                        }
                        self.gesture = TimelineGesture::ResizeStart {
                            original,
                            current_us: time,
                        };
                        true
                    }
                    TimelineGesture::ResizeEnd {
                        original,
                        current_us,
                    } => {
                        if current_us == time {
                            return false;
                        }
                        self.gesture = TimelineGesture::ResizeEnd {
                            original,
                            current_us: time,
                        };
                        true
                    }
                }
            }
            TimelineAction::PointerUp { x, cancelled } => {
                let time = self.time_at_x(x, width);
                let changed = match self.gesture {
                    TimelineGesture::Scrub {
                        original_cursor_us,
                        current_us,
                    } => {
                        let final_time = if cancelled {
                            original_cursor_us
                        } else {
                            time.unwrap_or(current_us)
                        };
                        self.cursor_us = self.bounds.clamp_time(final_time);
                        true
                    }
                    TimelineGesture::Select {
                        anchor_us,
                        current_us,
                    } => {
                        if !cancelled {
                            let final_current = time.unwrap_or(current_us);
                            if final_current != anchor_us {
                                let span = TimeSpan::normalized(anchor_us, final_current);
                                if let Some(clamped) = clamp_span(span, self.bounds) {
                                    self.selection = Some(clamped);
                                }
                            }
                        }
                        true
                    }
                    TimelineGesture::Move {
                        original,
                        anchor_us,
                        current_us,
                    } => {
                        if cancelled {
                            self.selection = Some(original);
                        } else {
                            let final_current = time.unwrap_or(current_us);
                            if let Some(span) = moved_span(
                                original,
                                i128::from(final_current) - i128::from(anchor_us),
                                self.bounds,
                            ) {
                                self.selection = Some(span);
                            }
                        }
                        true
                    }
                    TimelineGesture::ResizeStart {
                        original,
                        current_us,
                    } => {
                        if !cancelled {
                            let final_current = time.unwrap_or(current_us);
                            if let Some(span) =
                                resized_span(original, final_current, self.bounds, true)
                            {
                                self.selection = Some(span);
                            }
                        } else {
                            self.selection = Some(original);
                        }
                        true
                    }
                    TimelineGesture::ResizeEnd {
                        original,
                        current_us,
                    } => {
                        if !cancelled {
                            let final_current = time.unwrap_or(current_us);
                            if let Some(span) =
                                resized_span(original, final_current, self.bounds, false)
                            {
                                self.selection = Some(span);
                            }
                        } else {
                            self.selection = Some(original);
                        }
                        true
                    }
                    TimelineGesture::Idle { hover_us } => {
                        let next = time;
                        if hover_us == next {
                            false
                        } else {
                            self.gesture = TimelineGesture::Idle { hover_us: next };
                            true
                        }
                    }
                };
                if !matches!(self.gesture, TimelineGesture::Idle { .. }) {
                    self.gesture = TimelineGesture::Idle { hover_us: time };
                }
                if changed {
                    self.revision = self.revision.wrapping_add(1);
                }
                changed
            }
            TimelineAction::Wheel { delta_y } => {
                if !delta_y.is_finite() || self.bounds.span_us() == 0 {
                    return false;
                }
                let delta_fraction = clamp_f64(-f64::from(delta_y) * 0.002, -0.5, 0.5);
                let delta_us = (delta_fraction * self.bounds.span_us() as f64).round();
                let offset = if delta_us.is_finite() {
                    delta_us as i128
                } else {
                    0
                };
                let raw = i128::from(self.cursor_us) + offset;
                let low = i128::from(self.bounds.start_us);
                let high = i128::from(self.bounds.end_us_inclusive);
                let next = raw.clamp(low, high) as u64;
                if next == self.cursor_us {
                    return false;
                }
                self.cursor_us = next;
                if let TimelineGesture::Scrub {
                    original_cursor_us, ..
                } = self.gesture
                {
                    self.gesture = TimelineGesture::Scrub {
                        original_cursor_us,
                        current_us: next,
                    };
                }
                self.revision = self.revision.wrapping_add(1);
                true
            }
            TimelineAction::Key(action) => self.apply_key(action),
            TimelineAction::SetCursor { cursor_us } => self.set_cursor(cursor_us),
            TimelineAction::SetSelection { selection } => self.set_selection(selection),
        }
    }

    fn apply_key(&mut self, action: TimelineKeyAction) -> bool {
        match action {
            TimelineKeyAction::StepBackward | TimelineKeyAction::StepForward => {
                let span = self.bounds.span_us();
                if span == 0 {
                    return false;
                }
                let step = (span / 100).max(1);
                let next = if matches!(action, TimelineKeyAction::StepBackward) {
                    self.cursor_us.saturating_sub(step)
                } else {
                    self.cursor_us.saturating_add(step)
                };
                self.set_cursor(next)
            }
            TimelineKeyAction::JumpStart => self.set_cursor(self.bounds.start_us),
            TimelineKeyAction::JumpEnd => self.set_cursor(self.bounds.end_us_inclusive),
            TimelineKeyAction::ClearSelection => {
                if self.selection.is_some() {
                    self.selection = None;
                    self.revision = self.revision.wrapping_add(1);
                    true
                } else if !matches!(self.gesture, TimelineGesture::Idle { .. }) {
                    self.gesture = TimelineGesture::Idle { hover_us: None };
                    true
                } else {
                    false
                }
            }
        }
    }
}

pub fn timeline_shape(
    state: &TimelinePlotState,
    width: f32,
    height: f32,
    rem: f32,
    palette: Palette,
) -> Shape {
    let rem = sanitize_rem(rem);
    let width = sanitize_dimension(width, rem);
    let height = sanitize_dimension(height, rem);
    let mut shape = surface_shape(width, height, rem, palette);
    let plot = PlotRect::from_canvas(0.0, 0.0, width, height, rem, TIMELINE_PLOT_PAD_REM);
    let center_y = plot.top + plot.height * 0.5;
    let hairline = rem * HAIRLINE_REM;
    shape = push_rect(
        shape,
        plot.left,
        center_y - hairline * 0.5,
        plot.width,
        hairline,
        Palette::color(palette.border).alpha(0.8),
    );
    let activity = &state.activity;
    if !activity.is_empty() && activity.maximum() > 0 {
        let count = activity.len();
        let slot_width = plot.width / count as f32;
        let gap = (slot_width * 0.25).min(rem * SPARKLINE_GAP_REM);
        let bar_width = (slot_width - gap)
            .max(rem * HAIRLINE_REM)
            .min(slot_width.max(rem * HAIRLINE_REM));
        let max_height = (rem * REPLAY_ACTIVITY_BAR_MAX_HEIGHT_REM).min(plot.height * 0.5);
        let log_max = (f64::from(activity.maximum()) + 1.0).ln();
        let on_color = Palette::color(palette.event_on);
        let off_color = Palette::color(palette.event_off);
        if log_max.is_finite() && log_max > 0.0 {
            for index in 0..count {
                let Some((on_value, off_value)) = activity.bin(index) else {
                    continue;
                };
                let x = plot.left + index as f32 * slot_width + (slot_width - bar_width) * 0.5;
                if on_value > 0 {
                    let height_px =
                        max_height * ((f64::from(on_value) + 1.0).ln() / log_max) as f32;
                    let height_px = clamp_f32(height_px, rem * HAIRLINE_REM, max_height);
                    shape = push_rect(
                        shape,
                        x,
                        center_y - height_px,
                        bar_width,
                        height_px,
                        on_color,
                    );
                }
                if off_value > 0 {
                    let height_px =
                        max_height * ((f64::from(off_value) + 1.0).ln() / log_max) as f32;
                    let height_px = clamp_f32(height_px, rem * HAIRLINE_REM, max_height);
                    shape = push_rect(shape, x, center_y, bar_width, height_px, off_color);
                }
            }
        }
    }
    let accent = Palette::color(palette.accent);
    let handle_width = rem * TIMELINE_RANGE_HANDLE_WIDTH_REM;
    if let Some(span) = state.overlay_selection()
        && state.bounds.span_us() > 0
    {
        let x0 = plot.x(state.bounds.fraction_for_time(span.start_us));
        let x1 = plot.x(state.bounds.fraction_for_time(span.end_us));
        let width_px = (x1 - x0).abs().max(handle_width).min(plot.width);
        let left = clamp_f32(
            x0.min(x1),
            plot.left,
            (plot.right() - width_px).max(plot.left),
        );
        shape = push_rounded_rect(
            shape,
            left,
            plot.top,
            width_px,
            plot.height,
            rem * PLOT_SURFACE_RADIUS_REM * 0.5,
            accent.alpha(0.16),
        );
        for edge_x in [x0, x1] {
            let edge_left = clamp_f32(
                edge_x - handle_width * 0.5,
                plot.left,
                (plot.right() - handle_width).max(plot.left),
            );
            shape = push_rect(
                shape,
                edge_left,
                plot.top,
                handle_width,
                plot.height,
                accent.alpha(0.75),
            );
        }
    }
    let cursor_x = plot.x(state.bounds.fraction_for_time(state.cursor_us));
    let cursor_width = rem * TIMELINE_CURSOR_WIDTH_REM;
    let cursor_left = clamp_f32(
        cursor_x - cursor_width * 0.5,
        plot.left,
        (plot.right() - cursor_width).max(plot.left),
    );
    shape = push_rounded_rect(
        shape,
        cursor_left,
        plot.top,
        cursor_width,
        plot.height,
        cursor_width * 0.5,
        Palette::color(palette.text).alpha(0.92),
    );
    shape
}

pub fn timeline_view(app: &AppState, cx: &mut Cx<AppState>) -> El {
    let rem = rem_size_for_width(cx.window_width());
    let palette = Palette::for_dark(cx.system_dark());
    let paint_state = app.plots.timeline.clone();
    let elapsed = app
        .plots
        .timeline
        .bounds
        .elapsed_us(app.plots.timeline.cursor_us);
    let span = app.plots.timeline.bounds.span_us().max(1);
    let canvas = canvas_with(move |size, _| {
        let width = size.first().copied().unwrap_or(0.0);
        let height = size.get(1).copied().unwrap_or(0.0);
        timeline_shape(&paint_state, width, height, rem, palette)
    })
    .key("replay-timeline-plot")
    .role("slider")
    .label("Replay timeline")
    .range_value(elapsed as f64, 0.0, span as f64)
    .a11y_value("Replay timeline cursor")
    .w_full()
    .h(rem * TIMELINE_TRACK_HEIGHT_REM)
    .focusable(true)
    .on_drag(move |app: &mut AppState, drag: &mut Drag, _tx: &mut Tx| {
        let action = match drag.phase {
            Phase::Down => TimelineAction::PointerDown {
                x: drag.x,
                shift: drag.press_mods().shift,
            },
            Phase::Move => TimelineAction::PointerMove { x: drag.x },
            Phase::Up => TimelineAction::PointerUp {
                x: drag.x,
                cancelled: drag.cancelled(),
            },
        };
        app.plots.timeline.apply(action, drag.w);
    })
    .on_wheel(
        move |app: &mut AppState, event: WheelEvent, _tx: &mut Tx| -> bool {
            app.plots
                .timeline
                .apply(TimelineAction::Wheel { delta_y: event.dy }, 0.0)
        },
    )
    .on_key(
        move |app: &mut AppState, event: &KeyEvent, _tx: &mut Tx| -> bool {
            let Some(action) = TimelineKeyAction::from_key_event(event) else {
                return false;
            };
            app.plots.timeline.apply(TimelineAction::Key(action), 0.0);
            true
        },
    );
    col()
        .key("timeline-pane")
        .role("group")
        .label("Timeline")
        .w_full()
        .gap(rem * SPACE_XS_REM)
        .child(
            row()
                .key("timeline-header")
                .items_center()
                .gap(rem * SPACE_SM_REM)
                .child(text("Timeline").color(Palette::color(palette.text))),
        )
        .child(canvas)
}

#[cfg(test)]
mod tests {
    use super::super::style::assert_shape_finite_bounded;
    use super::*;

    fn bounds() -> SensorBounds {
        SensorBounds::new(0, 1_000_000).expect("bounds")
    }

    fn state() -> TimelinePlotState {
        let mut state = TimelinePlotState::default();
        assert!(state.set_bounds(bounds()));
        let on: Vec<u32> = (0..16).map(|index| index as u32 + 1).collect();
        let off: Vec<u32> = (0..16).map(|index| 16 - index as u32).collect();
        assert!(state.set_activity(&on, &off));
        state
    }

    #[test]
    fn bounds_convert_fractions_and_clamp_times() {
        let bounds = bounds();
        assert_eq!(bounds.span_us(), 1_000_000);
        assert_eq!(bounds.fraction_for_time(500_000), 0.5);
        assert_eq!(bounds.fraction_for_time(0), 0.0);
        assert_eq!(bounds.fraction_for_time(2_000_000), 1.0);
        assert_eq!(bounds.time_at_fraction(0.25), Some(250_000));
        assert_eq!(bounds.time_at_fraction(f32::NAN), Some(0));
        assert_eq!(bounds.time_at_fraction(2.0), Some(1_000_000));
        assert_eq!(bounds.clamp_time(5_000_000), 1_000_000);
        assert_eq!(bounds.elapsed_us(250_000), 250_000);
        assert_eq!(
            SensorBounds::new(10, 10).expect("point bounds").span_us(),
            0
        );
        assert_eq!(
            SensorBounds::new(10, 10)
                .expect("point bounds")
                .time_at_fraction(0.5),
            Some(10)
        );
        assert!(matches!(
            SensorBounds::new(20, 10).expect_err("unordered bounds"),
            PlotError::EmptyRange
        ));
    }

    #[test]
    fn activity_buffer_is_bounded_and_preserves_peak_bins() {
        let mut on = vec![0u32; 1_000];
        let mut off = vec![0u32; 1_000];
        on[999] = 90;
        off[0] = 70;
        let buffer = TimelineActivityBuffer::from_bins(&on, &off);
        assert_eq!(buffer.len(), MAX_TIMELINE_ACTIVITY_BINS);
        assert_eq!(buffer.maximum(), 90);
        let mut saw_on = false;
        let mut saw_off = false;
        for index in 0..buffer.len() {
            let (on_value, off_value) = buffer.bin(index).expect("bin");
            saw_on |= on_value == 90;
            saw_off |= off_value == 70;
        }
        assert!(saw_on && saw_off);
        assert!(buffer.bin(buffer.len()).is_none());
        let mismatched = TimelineActivityBuffer::from_bins(&[1, 2, 3], &[4]);
        assert_eq!(mismatched.len(), 1);
        assert_eq!(mismatched.bin(0), Some((1, 4)));
        assert!(TimelineActivityBuffer::from_bins(&[], &[]).is_empty());
    }

    #[test]
    fn scrub_drag_selection_move_and_resize_follow_one_transition_owner() {
        let mut state = state();
        let width = 1_000.0;
        assert!(state.apply(
            TimelineAction::PointerDown {
                x: 250.0,
                shift: false
            },
            width
        ));
        assert_eq!(state.cursor_us, 250_000);
        assert!(state.apply(TimelineAction::PointerMove { x: 500.0 }, width));
        assert_eq!(state.cursor_us, 500_000);
        assert!(state.apply(
            TimelineAction::PointerUp {
                x: 500.0,
                cancelled: false
            },
            width
        ));
        assert_eq!(state.cursor_us, 500_000);
        assert!(state.gesture.is_idle());
        assert!(state.apply(
            TimelineAction::PointerDown {
                x: 250.0,
                shift: false
            },
            width
        ));
        assert!(state.apply(TimelineAction::PointerMove { x: 400.0 }, width));
        assert_eq!(state.cursor_us, 400_000);
        assert!(state.apply(
            TimelineAction::PointerUp {
                x: 400.0,
                cancelled: true
            },
            width
        ));
        assert_eq!(state.cursor_us, 500_000);
        assert!(state.apply(
            TimelineAction::PointerDown {
                x: 200.0,
                shift: true
            },
            width
        ));
        assert!(state.apply(TimelineAction::PointerMove { x: 600.0 }, width));
        let draft = state.overlay_selection().expect("draft range");
        assert_eq!((draft.start_us, draft.end_us), (200_000, 600_000));
        assert!(state.apply(
            TimelineAction::PointerUp {
                x: 600.0,
                cancelled: false
            },
            width
        ));
        assert_eq!(
            state.selection,
            Some(TimeSpan {
                start_us: 200_000,
                end_us: 600_000,
            })
        );
        assert!(state.apply(
            TimelineAction::PointerDown {
                x: 400.0,
                shift: false
            },
            width
        ));
        assert!(state.apply(TimelineAction::PointerMove { x: 500.0 }, width));
        let moved = state.overlay_selection().expect("moved range");
        assert_eq!((moved.start_us, moved.end_us), (300_000, 700_000));
        assert!(state.apply(
            TimelineAction::PointerUp {
                x: 500.0,
                cancelled: false
            },
            width
        ));
        assert_eq!(
            state.selection,
            Some(TimeSpan {
                start_us: 300_000,
                end_us: 700_000,
            })
        );
        assert!(state.apply(
            TimelineAction::PointerDown {
                x: 300.0,
                shift: false
            },
            width
        ));
        assert!(state.apply(TimelineAction::PointerMove { x: 350.0 }, width));
        assert!(state.apply(
            TimelineAction::PointerUp {
                x: 350.0,
                cancelled: false
            },
            width
        ));
        assert_eq!(
            state.selection,
            Some(TimeSpan {
                start_us: 350_000,
                end_us: 700_000,
            })
        );
        assert!(state.apply(
            TimelineAction::PointerDown {
                x: 700.0,
                shift: false
            },
            width
        ));
        assert!(state.apply(TimelineAction::PointerMove { x: 800.0 }, width));
        assert!(state.apply(
            TimelineAction::PointerUp {
                x: 800.0,
                cancelled: false
            },
            width
        ));
        assert_eq!(
            state.selection,
            Some(TimeSpan {
                start_us: 350_000,
                end_us: 800_000,
            })
        );
    }

    #[test]
    fn wheel_keys_bounds_and_selection_clamp() {
        let mut state = state();
        assert!(state.apply(TimelineAction::Wheel { delta_y: -100.0 }, 0.0));
        assert!(state.cursor_us > 0);
        assert!(state.apply(TimelineAction::Key(TimelineKeyAction::JumpStart), 0.0));
        assert_eq!(state.cursor_us, 0);
        assert!(state.apply(TimelineAction::Key(TimelineKeyAction::StepForward), 0.0));
        assert_eq!(state.cursor_us, 10_000);
        assert!(state.apply(TimelineAction::Key(TimelineKeyAction::StepBackward), 0.0));
        assert_eq!(state.cursor_us, 0);
        assert!(state.apply(TimelineAction::Key(TimelineKeyAction::JumpEnd), 0.0));
        assert_eq!(state.cursor_us, 1_000_000);
        assert!(state.apply(
            TimelineAction::SetSelection {
                selection: Some(TimeSpan::normalized(200_000, 800_000)),
            },
            0.0
        ));
        assert_eq!(
            state.selection,
            Some(TimeSpan {
                start_us: 200_000,
                end_us: 800_000,
            })
        );
        assert!(state.apply(TimelineAction::Key(TimelineKeyAction::ClearSelection), 0.0));
        assert_eq!(state.selection, None);
        assert!(!state.apply(TimelineAction::Key(TimelineKeyAction::ClearSelection), 0.0));
        assert!(state.apply(
            TimelineAction::SetSelection {
                selection: Some(TimeSpan {
                    start_us: 900_000,
                    end_us: 5_000_000,
                }),
            },
            0.0
        ));
        assert_eq!(
            state.selection,
            Some(TimeSpan {
                start_us: 900_000,
                end_us: 1_000_000,
            })
        );
        assert!(state.set_selection(None));
        assert!(!state.set_selection(Some(TimeSpan {
            start_us: 100,
            end_us: 100,
        })));
        assert_eq!(state.selection, None);
        assert!(state.set_playing(true));
        assert!(!state.set_playing(true));
        assert!(state.set_loop_playback(true));
        assert!(!state.set_loop_playback(true));
        let narrower = SensorBounds::new(400_000, 600_000).expect("narrower");
        assert!(state.set_bounds(narrower));
        assert_eq!(state.cursor_us, 600_000);
        assert!(state.set_cursor(50_000));
        assert_eq!(state.cursor_us, 400_000);
        assert!(state.gesture.hover_us().is_none());
        assert_eq!(
            TimelineKeyAction::from_key_event(&KeyEvent::from(Key::Right)),
            Some(TimelineKeyAction::StepForward)
        );
        assert_eq!(
            TimelineKeyAction::from_key_event(&KeyEvent::from(Key::Home)),
            Some(TimelineKeyAction::JumpStart)
        );
        assert_eq!(
            TimelineKeyAction::from_key_event(&KeyEvent::from(Key::End)),
            Some(TimelineKeyAction::JumpEnd)
        );
        assert_eq!(
            TimelineKeyAction::from_key_event(&KeyEvent::from(Key::Escape)),
            Some(TimelineKeyAction::ClearSelection)
        );
        assert_eq!(
            TimelineKeyAction::from_key_event(&KeyEvent::from(Key::Text("x".into()))),
            None
        );
    }

    #[test]
    fn timeline_shapes_are_finite_and_bounded() {
        let palette = Palette::DARK;
        let mut state = state();
        assert!(state.apply(
            TimelineAction::PointerDown {
                x: 200.0,
                shift: true
            },
            1_000.0
        ));
        assert!(state.apply(TimelineAction::PointerMove { x: 700.0 }, 1_000.0));
        assert!(state.apply(
            TimelineAction::PointerUp {
                x: 700.0,
                cancelled: false
            },
            1_000.0
        ));
        let shape = timeline_shape(&state, 900.0, 80.0, 16.0, palette);
        assert!(!shape.is_empty());
        assert_shape_finite_bounded(&shape, 900.0, 80.0);
        let empty = timeline_shape(&TimelinePlotState::default(), 320.0, 40.0, 16.0, palette);
        assert!(!empty.is_empty());
        assert_shape_finite_bounded(&empty, 320.0, 40.0);
        let dense_on = vec![u32::MAX; 1_000];
        let dense_off = vec![u32::MAX; 1_000];
        let mut dense = TimelinePlotState::default();
        assert!(dense.set_bounds(bounds()));
        assert!(dense.set_activity(&dense_on, &dense_off));
        assert!(dense.set_cursor(500_000));
        let dense_shape = timeline_shape(&dense, 900.0, 80.0, 16.0, palette);
        assert_shape_finite_bounded(&dense_shape, 900.0, 80.0);
        assert!(dense_shape.retained_bytes() < 512 * 1024);
    }
}
