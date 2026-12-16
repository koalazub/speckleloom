use std::time::{Duration, Instant};

use super::protocol::PlaybackSelection;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Playback {
    #[default]
    Paused,
    Playing,
}

impl Playback {
    pub(super) fn from_playing(playing: bool) -> Self {
        if playing { Self::Playing } else { Self::Paused }
    }

    pub(super) fn is_playing(self) -> bool {
        matches!(self, Self::Playing)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ImmediateFrame {
    #[default]
    NotRequested,
    Requested,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SourceState {
    #[default]
    Active,
    Exhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FrameDisposition {
    Keep,
    Discard,
}

pub(super) struct PositionReset {
    pub(super) cursor_us: u64,
    pub(super) delivered_endpoint_us: u64,
    pub(super) immediate: ImmediateFrame,
    pub(super) output_frame: FrameDisposition,
}

pub(super) struct TimelineState {
    pub(super) playback_start_us: u64,
    pub(super) playback_end_us: u64,
    pub(super) playback_loop: bool,
    pub(super) cursor_us: u64,
    pub(super) delivered_endpoint_us: Option<u64>,
    pub(super) playback: Playback,
    pub(super) rate: f64,
    pub(super) pacing_anchor_us: u64,
    pub(super) pacing_anchor_at: Instant,
    pub(super) source: SourceState,
    pub(super) navigation_generation: u64,
    pub(super) selection: PlaybackSelection,
}

impl TimelineState {
    pub(super) fn should_loop_now(&self) -> bool {
        self.playback_loop && self.playback.is_playing() && self.source == SourceState::Exhausted
    }

    pub(super) fn playback_range(&self, start_us: u64, end_us: u64) -> (u64, u64) {
        self.playback_range_with(self.selection, start_us, end_us)
    }

    pub(super) fn playback_range_with(
        &self,
        selection: PlaybackSelection,
        start_us: u64,
        end_us: u64,
    ) -> (u64, u64) {
        let start_us = selection
            .in_point_us()
            .unwrap_or(self.playback_start_us)
            .clamp(start_us, end_us);
        let end_exclusive = selection
            .out_point_us_exclusive()
            .unwrap_or_else(|| u128::from(self.playback_end_us) + 1);
        let end_inclusive = u64::try_from(end_exclusive.saturating_sub(1))
            .unwrap_or(u64::MAX)
            .clamp(start_us, end_us);
        (start_us, end_inclusive)
    }

    pub(super) fn reset_pacing(&mut self) {
        self.pacing_anchor_us = self.delivered_endpoint_us.unwrap_or(self.cursor_us);
        self.pacing_anchor_at = Instant::now();
    }

    pub(super) fn pacing_deadline(&self, endpoint_us: u64) -> Instant {
        pacing_deadline(
            self.pacing_anchor_at,
            self.pacing_anchor_us,
            endpoint_us,
            self.rate,
        )
    }
}

pub(super) fn pacing_deadline(
    anchor_at: Instant,
    anchor_us: u64,
    endpoint_us: u64,
    rate: f64,
) -> Instant {
    let elapsed_us = endpoint_us.saturating_sub(anchor_us);
    anchor_at + Duration::from_secs_f64(elapsed_us as f64 / (1_000_000.0 * rate))
}
