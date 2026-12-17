#[cfg(test)]
use std::time::Instant;

pub(super) use native_replay::replay_core::ImmediateFrame;
#[cfg(test)]
use native_replay::replay_core::pacing_delay;
#[cfg(test)]
pub(super) use native_replay::replay_core::{Playback, SourceState, TimelineState};

#[cfg(test)]
pub(super) fn pacing_deadline(
    anchor_at: Instant,
    anchor_us: u64,
    endpoint_us: u64,
    rate: f64,
) -> Instant {
    anchor_at + pacing_delay(anchor_us, endpoint_us, rate)
}
