use event_filters::PlaybackSelection;

use super::time::{ReplayTime, pacing_delay};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Playback {
    #[default]
    Paused,
    Playing,
}

impl Playback {
    pub fn from_playing(playing: bool) -> Self {
        if playing { Self::Playing } else { Self::Paused }
    }

    pub fn is_playing(self) -> bool {
        matches!(self, Self::Playing)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImmediateFrame {
    #[default]
    NotRequested,
    Requested,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SourceState {
    #[default]
    Active,
    Exhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameDisposition {
    Keep,
    Discard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PositionReset {
    pub cursor_us: u64,
    pub delivered_endpoint_us: u64,
    pub immediate: ImmediateFrame,
    pub output_frame: FrameDisposition,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TimelineState {
    pub playback_start_us: u64,
    pub playback_end_us: u64,
    pub playback_loop: bool,
    pub cursor_us: u64,
    pub delivered_endpoint_us: Option<u64>,
    pub playback: Playback,
    pub rate: f64,
    pub pacing_anchor_us: u64,
    pub pacing_anchor_at: ReplayTime,
    pub source: SourceState,
    pub navigation_generation: u64,
    pub selection: PlaybackSelection,
}

impl TimelineState {
    pub fn should_loop_now(&self) -> bool {
        self.playback_loop && self.playback.is_playing() && self.source == SourceState::Exhausted
    }

    pub fn playback_range(&self, start_us: u64, end_us: u64) -> (u64, u64) {
        self.playback_range_with(self.selection, start_us, end_us)
    }

    pub fn playback_range_with(
        &self,
        selection: PlaybackSelection,
        start_us: u64,
        end_us: u64,
    ) -> (u64, u64) {
        let start_us = match selection.in_point_us() {
            Some(in_point_us) => in_point_us,
            None => self.playback_start_us,
        }
        .clamp(start_us, end_us);
        let end_exclusive = match selection.out_point_us_exclusive() {
            Some(out_point_us_exclusive) => out_point_us_exclusive,
            None => u128::from(self.playback_end_us) + 1,
        };
        let end_inclusive = match u64::try_from(end_exclusive.saturating_sub(1)) {
            Ok(end_inclusive) => end_inclusive,
            Err(_) => u64::MAX,
        }
        .clamp(start_us, end_us);
        (start_us, end_inclusive)
    }

    pub fn reset_pacing(&mut self, now: ReplayTime) {
        self.pacing_anchor_us = match self.delivered_endpoint_us {
            Some(delivered_endpoint_us) => delivered_endpoint_us,
            None => self.cursor_us,
        };
        self.pacing_anchor_at = now;
    }

    pub fn pacing_deadline(&self, endpoint_us: u64) -> ReplayTime {
        pacing_deadline(
            self.pacing_anchor_at,
            self.pacing_anchor_us,
            endpoint_us,
            self.rate,
        )
    }
}

pub fn pacing_deadline(
    anchor_at: ReplayTime,
    anchor_us: u64,
    endpoint_us: u64,
    rate: f64,
) -> ReplayTime {
    anchor_at.saturating_add(pacing_delay(anchor_us, endpoint_us, rate))
}
