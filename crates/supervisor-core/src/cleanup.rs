use std::fmt;

use crate::{ProcessTable, Signal};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CleanupPolicy {
    pub graceful_ns: u64,
    pub interrupt_ns: u64,
    pub kill_ns: u64,
}

impl CleanupPolicy {
    pub const fn new(graceful_ns: u64, interrupt_ns: u64, kill_ns: u64) -> Self {
        Self {
            graceful_ns,
            interrupt_ns,
            kill_ns,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CleanupStage {
    Idle,
    Graceful { deadline_ns: u64 },
    Interrupt { deadline_ns: u64 },
    Kill { deadline_ns: u64 },
    Reaping,
    Complete,
    TimedOut,
    Poisoned,
}

impl CleanupStage {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Graceful { .. } => "graceful",
            Self::Interrupt { .. } => "interrupt",
            Self::Kill { .. } => "kill",
            Self::Reaping => "reaping",
            Self::Complete => "complete",
            Self::TimedOut => "timed_out",
            Self::Poisoned => "poisoned",
        }
    }

    pub const fn deadline_ns(self) -> Option<u64> {
        match self {
            Self::Graceful { deadline_ns }
            | Self::Interrupt { deadline_ns }
            | Self::Kill { deadline_ns } => Some(deadline_ns),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CleanupEvent {
    Request { now_ns: u64 },
    GracefulDeadline { now_ns: u64 },
    InterruptDeadline { now_ns: u64 },
    KillDeadline { now_ns: u64 },
    WorkerExited,
    ReapComplete,
    LockPoisoned,
}

impl CleanupEvent {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Request { .. } => "request",
            Self::GracefulDeadline { .. } => "graceful_deadline",
            Self::InterruptDeadline { .. } => "interrupt_deadline",
            Self::KillDeadline { .. } => "kill_deadline",
            Self::WorkerExited => "worker_exited",
            Self::ReapComplete => "reap_complete",
            Self::LockPoisoned => "lock_poisoned",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CleanupEffect {
    SendShutdown,
    SignalProcessGroup(Signal),
    ReapProcesses,
    Complete,
    TimedOut,
    Rejected,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CleanupError {
    InvalidTransition {
        stage: CleanupStage,
        event: &'static str,
    },
    DeadlineNotReached {
        stage: CleanupStage,
        now_ns: u64,
        deadline_ns: u64,
    },
    LockPoisoned,
    Process(crate::process::ProcessError),
}

impl fmt::Display for CleanupError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTransition { stage, event } => write!(
                formatter,
                "cleanup cannot apply {event} during {}",
                stage.label()
            ),
            Self::DeadlineNotReached {
                stage,
                now_ns,
                deadline_ns,
            } => write!(
                formatter,
                "cleanup deadline for {} is {deadline_ns} ns, current time {now_ns} ns",
                stage.label()
            ),
            Self::LockPoisoned => formatter.write_str("cleanup owner lock is poisoned"),
            Self::Process(error) => write!(formatter, "cleanup process reap failed: {error}"),
        }
    }
}

impl std::error::Error for CleanupError {}

pub struct CleanupOwner {
    stage: CleanupStage,
    policy: CleanupPolicy,
    escalations: u32,
    shutdown_sent: bool,
}

impl CleanupOwner {
    pub const fn new(policy: CleanupPolicy) -> Self {
        Self {
            stage: CleanupStage::Idle,
            policy,
            escalations: 0,
            shutdown_sent: false,
        }
    }

    pub const fn stage(&self) -> CleanupStage {
        self.stage
    }

    pub const fn escalations(&self) -> u32 {
        self.escalations
    }

    pub const fn shutdown_was_sent(&self) -> bool {
        self.shutdown_sent
    }

    pub fn apply(
        &mut self,
        event: CleanupEvent,
        _now_ns: u64,
    ) -> Result<CleanupEffect, CleanupError> {
        if matches!(self.stage, CleanupStage::Poisoned) {
            return Err(CleanupError::LockPoisoned);
        }
        if matches!(event, CleanupEvent::LockPoisoned) {
            self.stage = CleanupStage::Poisoned;
            return Err(CleanupError::LockPoisoned);
        }
        let effect = match (self.stage, event) {
            (CleanupStage::Idle, CleanupEvent::Request { now_ns }) => {
                self.stage = CleanupStage::Graceful {
                    deadline_ns: now_ns.saturating_add(self.policy.graceful_ns),
                };
                self.shutdown_sent = true;
                CleanupEffect::SendShutdown
            }
            (CleanupStage::Graceful { deadline_ns }, CleanupEvent::GracefulDeadline { now_ns }) => {
                if now_ns < deadline_ns {
                    return Err(CleanupError::DeadlineNotReached {
                        stage: self.stage,
                        now_ns,
                        deadline_ns,
                    });
                }
                self.escalations = self.escalations.saturating_add(1);
                self.stage = CleanupStage::Interrupt {
                    deadline_ns: now_ns.saturating_add(self.policy.interrupt_ns),
                };
                CleanupEffect::SignalProcessGroup(Signal::Interrupt)
            }
            (
                CleanupStage::Interrupt { deadline_ns },
                CleanupEvent::InterruptDeadline { now_ns },
            ) => {
                if now_ns < deadline_ns {
                    return Err(CleanupError::DeadlineNotReached {
                        stage: self.stage,
                        now_ns,
                        deadline_ns,
                    });
                }
                self.escalations = self.escalations.saturating_add(1);
                self.stage = CleanupStage::Kill {
                    deadline_ns: now_ns.saturating_add(self.policy.kill_ns),
                };
                CleanupEffect::SignalProcessGroup(Signal::Kill)
            }
            (CleanupStage::Kill { deadline_ns }, CleanupEvent::KillDeadline { now_ns }) => {
                if now_ns < deadline_ns {
                    return Err(CleanupError::DeadlineNotReached {
                        stage: self.stage,
                        now_ns,
                        deadline_ns,
                    });
                }
                self.stage = CleanupStage::TimedOut;
                CleanupEffect::TimedOut
            }
            (
                CleanupStage::Graceful { .. }
                | CleanupStage::Interrupt { .. }
                | CleanupStage::Kill { .. },
                CleanupEvent::WorkerExited,
            )
            | (CleanupStage::Reaping, CleanupEvent::WorkerExited) => {
                self.stage = CleanupStage::Reaping;
                CleanupEffect::ReapProcesses
            }
            (CleanupStage::Reaping, CleanupEvent::ReapComplete) => {
                self.stage = CleanupStage::Complete;
                CleanupEffect::Complete
            }
            (stage, event) => {
                return Err(CleanupError::InvalidTransition {
                    stage,
                    event: event.name(),
                });
            }
        };
        Ok(effect)
    }

    pub fn reap_available(
        &mut self,
        table: &mut ProcessTable,
        now_ns: u64,
    ) -> Result<Vec<(crate::Pid, crate::ExitStatus)>, CleanupError> {
        let reaped = table.reap_all_exited().map_err(CleanupError::Process)?;
        if matches!(self.stage, CleanupStage::Reaping)
            && table.unreaped_pids().is_empty()
            && matches!(
                self.apply(CleanupEvent::ReapComplete, now_ns),
                Ok(CleanupEffect::Complete)
            )
        {
            return Ok(reaped);
        }
        Ok(reaped)
    }
}
