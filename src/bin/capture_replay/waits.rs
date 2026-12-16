use std::{
    sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError},
    time::Instant,
};

use super::{
    preview::PreviewRuntime,
    timeline::{ImmediateFrame, Playback, SourceState},
    transport::ControlEvent,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WaitOutcome {
    Ready,
    FrameDue,
    Interrupted,
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WaitPlan {
    Immediate,
    Until(Instant),
    Idle,
}

impl WaitPlan {
    pub(super) fn from_deadline(deadline: Instant, now: Instant) -> Self {
        if deadline <= now {
            Self::Immediate
        } else {
            Self::Until(deadline)
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum WaitWake {
    Control(Box<ControlEvent>),
    Deadline,
    Disconnected,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct WakeCounters {
    pub(super) immediate_rounds: u64,
    pub(super) timed_waits: u64,
    pub(super) idle_waits: u64,
    pub(super) control_events: u64,
    pub(super) deadline_wakes: u64,
    pub(super) frames_emitted: u64,
}

impl WakeCounters {
    pub(super) fn render(&self) -> String {
        format!(
            "immediate_rounds={} timed_waits={} idle_waits={} control_events={} deadline_wakes={} frames_emitted={}",
            self.immediate_rounds,
            self.timed_waits,
            self.idle_waits,
            self.control_events,
            self.deadline_wakes,
            self.frames_emitted
        )
    }
}

pub(super) fn wait_for_control(
    controls: &Receiver<ControlEvent>,
    plan: WaitPlan,
    counters: &mut WakeCounters,
) -> WaitWake {
    match plan {
        WaitPlan::Immediate => {
            counters.immediate_rounds = counters.immediate_rounds.saturating_add(1);
            match controls.try_recv() {
                Ok(event) => {
                    counters.control_events = counters.control_events.saturating_add(1);
                    WaitWake::Control(Box::new(event))
                }
                Err(TryRecvError::Empty) => WaitWake::Deadline,
                Err(TryRecvError::Disconnected) => WaitWake::Disconnected,
            }
        }
        WaitPlan::Until(deadline) => {
            counters.timed_waits = counters.timed_waits.saturating_add(1);
            let remaining = deadline.saturating_duration_since(Instant::now());
            match controls.recv_timeout(remaining) {
                Ok(event) => {
                    counters.control_events = counters.control_events.saturating_add(1);
                    WaitWake::Control(Box::new(event))
                }
                Err(RecvTimeoutError::Timeout) => {
                    counters.deadline_wakes = counters.deadline_wakes.saturating_add(1);
                    WaitWake::Deadline
                }
                Err(RecvTimeoutError::Disconnected) => WaitWake::Disconnected,
            }
        }
        WaitPlan::Idle => {
            counters.idle_waits = counters.idle_waits.saturating_add(1);
            match controls.recv() {
                Ok(event) => {
                    counters.control_events = counters.control_events.saturating_add(1);
                    WaitWake::Control(Box::new(event))
                }
                Err(_) => WaitWake::Disconnected,
            }
        }
    }
}

pub(super) fn preview_frame_pending(preview_state: &PreviewRuntime) -> bool {
    preview_state.has_data() && !preview_state.is_paused() && preview_state.is_dirty()
}

pub(super) fn frame_due(
    preview_state: &PreviewRuntime,
    immediate: ImmediateFrame,
    next_frame_at: Instant,
    now: Instant,
) -> bool {
    if !preview_state.has_data() {
        return false;
    }
    if preview_state.is_paused() && immediate != ImmediateFrame::Requested {
        return false;
    }
    immediate == ImmediateFrame::Requested || (preview_state.is_dirty() && now >= next_frame_at)
}

pub(super) fn replay_wait_plan(
    immediate: ImmediateFrame,
    playback: Playback,
    playback_loop: bool,
    source: SourceState,
    preview_state: &PreviewRuntime,
    next_frame_at: Instant,
    now: Instant,
) -> WaitPlan {
    if immediate == ImmediateFrame::Requested {
        return WaitPlan::Immediate;
    }
    if playback.is_playing() && source == SourceState::Active {
        return WaitPlan::Immediate;
    }
    if preview_frame_pending(preview_state) {
        return WaitPlan::from_deadline(next_frame_at, now);
    }
    if playback_loop && playback.is_playing() && source == SourceState::Exhausted {
        return WaitPlan::from_deadline(next_frame_at, now);
    }
    WaitPlan::Idle
}

pub(super) fn synthetic_wait_plan(
    preview_state: &PreviewRuntime,
    next_frame_at: Instant,
    now: Instant,
) -> WaitPlan {
    if preview_frame_pending(preview_state) {
        WaitPlan::from_deadline(next_frame_at, now)
    } else {
        WaitPlan::Idle
    }
}
