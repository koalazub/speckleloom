use super::preview::PreviewRuntime;
use super::time::ReplayTime;
use super::timeline::{ImmediateFrame, Playback, SourceState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayWaitKind {
    Frame,
    LoopFrame,
    Diagnostics,
    Pacing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayWaitPlan {
    Immediate,
    Until {
        deadline: ReplayTime,
        kind: ReplayWaitKind,
    },
    Idle,
}

impl ReplayWaitPlan {
    pub fn from_deadline(deadline: ReplayTime, now: ReplayTime, kind: ReplayWaitKind) -> Self {
        if deadline <= now {
            Self::Immediate
        } else {
            Self::Until { deadline, kind }
        }
    }
}

pub fn preview_frame_pending(preview_state: &PreviewRuntime) -> bool {
    preview_state.has_data() && !preview_state.is_paused() && preview_state.is_dirty()
}

pub fn frame_due(
    preview_state: &PreviewRuntime,
    immediate: ImmediateFrame,
    next_frame_at: ReplayTime,
    now: ReplayTime,
) -> bool {
    if !preview_state.has_data() {
        return false;
    }
    if preview_state.is_paused() && immediate != ImmediateFrame::Requested {
        return false;
    }
    immediate == ImmediateFrame::Requested || (preview_state.is_dirty() && now >= next_frame_at)
}

pub fn replay_wait_plan(
    immediate: ImmediateFrame,
    playback: Playback,
    playback_loop: bool,
    source: SourceState,
    preview_state: &PreviewRuntime,
    next_frame_at: ReplayTime,
    now: ReplayTime,
) -> ReplayWaitPlan {
    if immediate == ImmediateFrame::Requested {
        return ReplayWaitPlan::Immediate;
    }
    if playback.is_playing() && source == SourceState::Active {
        return ReplayWaitPlan::Immediate;
    }
    if preview_frame_pending(preview_state) {
        return ReplayWaitPlan::from_deadline(next_frame_at, now, ReplayWaitKind::Frame);
    }
    if playback_loop && playback.is_playing() && source == SourceState::Exhausted {
        return ReplayWaitPlan::from_deadline(next_frame_at, now, ReplayWaitKind::LoopFrame);
    }
    ReplayWaitPlan::Idle
}

pub fn synthetic_wait_plan(
    preview_state: &PreviewRuntime,
    next_frame_at: ReplayTime,
    now: ReplayTime,
) -> ReplayWaitPlan {
    if preview_frame_pending(preview_state) {
        ReplayWaitPlan::from_deadline(next_frame_at, now, ReplayWaitKind::Frame)
    } else {
        ReplayWaitPlan::Idle
    }
}
