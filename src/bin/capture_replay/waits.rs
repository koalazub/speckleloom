use std::time::{Duration, Instant};

use native_replay::replay_core::{
    self, PreviewRuntime, ReplayTime, ReplayWaitPlan as CoreWaitPlan,
};

pub(super) use native_replay::replay_core::WakeCounters;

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

    pub(super) fn from_core(plan: CoreWaitPlan, origin: Instant) -> Self {
        match plan {
            CoreWaitPlan::Immediate => Self::Immediate,
            CoreWaitPlan::Idle => Self::Idle,
            CoreWaitPlan::Until { deadline, .. } => Self::Until(
                origin + Duration::from_nanos(deadline.nanoseconds()),
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum WaitWake {
    Control(Box<super::transport::ControlEvent>),
    Deadline,
    Disconnected,
}

fn relative_time(deadline: Instant, now: Instant) -> ReplayTime {
    ReplayTime::from_duration_saturating(deadline.saturating_duration_since(now))
}

pub(super) fn frame_due(
    preview_state: &PreviewRuntime,
    immediate: replay_core::ImmediateFrame,
    next_frame_at: Instant,
    now: Instant,
) -> bool {
    replay_core::frame_due(
        preview_state,
        immediate,
        relative_time(next_frame_at, now),
        ReplayTime::ZERO,
    )
}

#[cfg(test)]
pub(super) fn replay_wait_plan(
    immediate: replay_core::ImmediateFrame,
    playback: replay_core::Playback,
    playback_loop: bool,
    source: replay_core::SourceState,
    preview_state: &PreviewRuntime,
    next_frame_at: Instant,
    now: Instant,
) -> WaitPlan {
    let plan = replay_core::replay_wait_plan(
        immediate,
        playback,
        playback_loop,
        source,
        preview_state,
        relative_time(next_frame_at, now),
        ReplayTime::ZERO,
    );
    match plan {
        CoreWaitPlan::Immediate => WaitPlan::Immediate,
        CoreWaitPlan::Idle => WaitPlan::Idle,
        CoreWaitPlan::Until { deadline, .. } => WaitPlan::from_deadline(
            now + Duration::from_nanos(deadline.nanoseconds()),
            now,
        ),
    }
}

pub(super) fn synthetic_wait_plan(
    preview_state: &PreviewRuntime,
    next_frame_at: Instant,
    now: Instant,
) -> WaitPlan {
    let plan = replay_core::synthetic_wait_plan(
        preview_state,
        relative_time(next_frame_at, now),
        ReplayTime::ZERO,
    );
    match plan {
        CoreWaitPlan::Immediate => WaitPlan::Immediate,
        CoreWaitPlan::Idle => WaitPlan::Idle,
        CoreWaitPlan::Until { deadline, .. } => WaitPlan::from_deadline(
            now + Duration::from_nanos(deadline.nanoseconds()),
            now,
        ),
    }
}

pub(super) fn wait_for_control(
    controls: &std::sync::mpsc::Receiver<super::transport::ControlEvent>,
    plan: WaitPlan,
    counters: &mut WakeCounters,
) -> WaitWake {
    match plan {
        WaitPlan::Immediate => {
            counters.note_immediate_round();
            match controls.try_recv() {
                Ok(event) => {
                    counters.note_control_event();
                    WaitWake::Control(Box::new(event))
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => WaitWake::Deadline,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => WaitWake::Disconnected,
            }
        }
        WaitPlan::Until(deadline) => {
            counters.note_timed_wait();
            let remaining = deadline.saturating_duration_since(Instant::now());
            match controls.recv_timeout(remaining) {
                Ok(event) => {
                    counters.note_control_event();
                    WaitWake::Control(Box::new(event))
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    counters.note_deadline_wake();
                    WaitWake::Deadline
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => WaitWake::Disconnected,
            }
        }
        WaitPlan::Idle => {
            counters.note_idle_wait();
            match controls.recv() {
                Ok(event) => {
                    counters.note_control_event();
                    WaitWake::Control(Box::new(event))
                }
                Err(_) => WaitWake::Disconnected,
            }
        }
    }
}
