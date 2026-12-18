pub const SHUTDOWN_CLEANUP_TIMEOUT_SECONDS: f64 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShutdownIntent {
    CloseWindow,
    QuitApplication,
}

impl ShutdownIntent {
    pub const fn label(self) -> &'static str {
        match self {
            Self::CloseWindow => "window close",
            Self::QuitApplication => "Quit",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShutdownRejection {
    DeadlineExpired,
    CleanupIncomplete,
}

impl ShutdownRejection {
    pub const fn label(self) -> &'static str {
        match self {
            Self::DeadlineExpired => "cleanup deadline expired",
            Self::CleanupIncomplete => "cleanup did not finish",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShutdownOutcome {
    Approved,
    Rejected(ShutdownRejection),
}

impl ShutdownOutcome {
    pub const fn rejected(self) -> bool {
        matches!(self, Self::Rejected(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShutdownAction {
    None,
    Wait,
    Approved,
    Rejected(ShutdownRejection),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShutdownSnapshot {
    pub intent: Option<ShutdownIntent>,
    pub generation: u64,
    pub deadline: Option<f64>,
    pub outcome: Option<ShutdownOutcome>,
    pub admission_closed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ShutdownPhase {
    Idle,
    Waiting {
        intent: ShutdownIntent,
        generation: u64,
        deadline: f64,
        settled: bool,
    },
    Approved {
        intent: ShutdownIntent,
        generation: u64,
    },
    Rejected {
        intent: ShutdownIntent,
        generation: u64,
        reason: ShutdownRejection,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShutdownCoordinator {
    phase: ShutdownPhase,
    next_generation: u64,
}

impl Default for ShutdownCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl ShutdownCoordinator {
    pub fn new() -> Self {
        Self {
            phase: ShutdownPhase::Idle,
            next_generation: 1,
        }
    }

    pub fn phase(&self) -> ShutdownPhaseView {
        match self.phase {
            ShutdownPhase::Idle => ShutdownPhaseView::Idle,
            ShutdownPhase::Waiting {
                intent,
                generation,
                deadline,
                settled,
            } => ShutdownPhaseView::Waiting {
                intent,
                generation,
                deadline,
                settled,
            },
            ShutdownPhase::Approved { intent, generation } => {
                ShutdownPhaseView::Approved { intent, generation }
            }
            ShutdownPhase::Rejected {
                intent,
                generation,
                reason,
            } => ShutdownPhaseView::Rejected {
                intent,
                generation,
                reason,
            },
        }
    }

    pub fn snapshot(&self) -> ShutdownSnapshot {
        match self.phase {
            ShutdownPhase::Idle => ShutdownSnapshot {
                intent: None,
                generation: 0,
                deadline: None,
                outcome: None,
                admission_closed: false,
            },
            ShutdownPhase::Waiting {
                intent,
                generation,
                deadline,
                ..
            } => ShutdownSnapshot {
                intent: Some(intent),
                generation,
                deadline: Some(deadline),
                outcome: None,
                admission_closed: true,
            },
            ShutdownPhase::Approved { intent, generation } => ShutdownSnapshot {
                intent: Some(intent),
                generation,
                deadline: None,
                outcome: Some(ShutdownOutcome::Approved),
                admission_closed: true,
            },
            ShutdownPhase::Rejected {
                intent,
                generation,
                reason,
            } => ShutdownSnapshot {
                intent: Some(intent),
                generation,
                deadline: None,
                outcome: Some(ShutdownOutcome::Rejected(reason)),
                admission_closed: true,
            },
        }
    }

    pub fn admission_closed(&self) -> bool {
        !matches!(self.phase, ShutdownPhase::Idle)
    }

    pub fn generation(&self) -> u64 {
        self.snapshot().generation
    }

    pub fn deadline(&self) -> Option<f64> {
        match self.phase {
            ShutdownPhase::Waiting {
                deadline,
                settled: false,
                ..
            } => Some(deadline),
            _ => None,
        }
    }

    pub fn is_waiting(&self) -> bool {
        matches!(self.phase, ShutdownPhase::Waiting { .. })
    }

    pub fn outcome(&self) -> Option<ShutdownOutcome> {
        self.snapshot().outcome
    }

    pub fn begin(&mut self, intent: ShutdownIntent, clock: f64) -> (u64, f64) {
        match self.phase {
            ShutdownPhase::Waiting {
                generation,
                deadline,
                ..
            } => (generation, deadline),
            _ => {
                let generation = self.next_generation;
                self.next_generation = self.next_generation.wrapping_add(1).max(1);
                let deadline = clock + SHUTDOWN_CLEANUP_TIMEOUT_SECONDS;
                self.phase = ShutdownPhase::Waiting {
                    intent,
                    generation,
                    deadline,
                    settled: false,
                };
                (generation, deadline)
            }
        }
    }

    pub fn note_cleanup_settled(&mut self, generation: u64) -> bool {
        match &mut self.phase {
            ShutdownPhase::Waiting {
                generation: current,
                settled,
                ..
            } if *current == generation => {
                *settled = true;
                true
            }
            _ => false,
        }
    }

    pub fn advance(&mut self, clock: f64) -> ShutdownAction {
        match self.phase {
            ShutdownPhase::Idle => ShutdownAction::None,
            ShutdownPhase::Waiting {
                intent,
                generation,
                deadline,
                settled,
            } => {
                if settled {
                    self.phase = ShutdownPhase::Approved { intent, generation };
                    ShutdownAction::Approved
                } else if clock >= deadline {
                    self.phase = ShutdownPhase::Rejected {
                        intent,
                        generation,
                        reason: ShutdownRejection::DeadlineExpired,
                    };
                    ShutdownAction::Rejected(ShutdownRejection::DeadlineExpired)
                } else {
                    ShutdownAction::Wait
                }
            }
            ShutdownPhase::Approved { .. } => ShutdownAction::Approved,
            ShutdownPhase::Rejected { reason, .. } => ShutdownAction::Rejected(reason),
        }
    }

    pub fn reject_cleanup_incomplete(&mut self) -> Option<u64> {
        match self.phase {
            ShutdownPhase::Waiting {
                intent, generation, ..
            } => {
                self.phase = ShutdownPhase::Rejected {
                    intent,
                    generation,
                    reason: ShutdownRejection::CleanupIncomplete,
                };
                Some(generation)
            }
            _ => None,
        }
    }

    pub fn reopen_after_rejection(&mut self) -> bool {
        match self.phase {
            ShutdownPhase::Rejected { .. } => {
                self.next_generation = self.next_generation.wrapping_add(1).max(1);
                self.phase = ShutdownPhase::Idle;
                true
            }
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ShutdownPhaseView {
    Idle,
    Waiting {
        intent: ShutdownIntent,
        generation: u64,
        deadline: f64,
        settled: bool,
    },
    Approved {
        intent: ShutdownIntent,
        generation: u64,
    },
    Rejected {
        intent: ShutdownIntent,
        generation: u64,
        reason: ShutdownRejection,
    },
}

#[cfg(test)]
mod tests {
    use super::{
        SHUTDOWN_CLEANUP_TIMEOUT_SECONDS, ShutdownAction, ShutdownCoordinator, ShutdownIntent,
        ShutdownRejection,
    };

    #[test]
    fn cleanup_settlement_approves_and_deadline_rejects() {
        let mut coordinator = ShutdownCoordinator::new();
        let (generation, deadline) = coordinator.begin(ShutdownIntent::QuitApplication, 3.0);
        assert_eq!(deadline, 3.0 + SHUTDOWN_CLEANUP_TIMEOUT_SECONDS);
        assert_eq!(coordinator.advance(4.0), ShutdownAction::Wait);
        assert!(coordinator.note_cleanup_settled(generation));
        assert_eq!(coordinator.advance(4.5), ShutdownAction::Approved);
        assert!(coordinator.snapshot().outcome == Some(super::ShutdownOutcome::Approved));

        let mut expired = ShutdownCoordinator::new();
        let (_, deadline) = expired.begin(ShutdownIntent::CloseWindow, 0.0);
        assert_eq!(
            expired.advance(deadline),
            ShutdownAction::Rejected(ShutdownRejection::DeadlineExpired)
        );
        assert_eq!(
            expired.advance(deadline + 1.0),
            ShutdownAction::Rejected(ShutdownRejection::DeadlineExpired)
        );
    }

    #[test]
    fn late_cleanup_from_old_generation_cannot_revive_reopened_shutdown() {
        let mut coordinator = ShutdownCoordinator::new();
        let (first_generation, deadline) = coordinator.begin(ShutdownIntent::QuitApplication, 0.0);
        assert_eq!(
            coordinator.advance(deadline + 0.1),
            ShutdownAction::Rejected(ShutdownRejection::DeadlineExpired)
        );
        assert!(coordinator.reopen_after_rejection());
        assert!(!coordinator.admission_closed());
        let (second_generation, _) =
            coordinator.begin(ShutdownIntent::QuitApplication, deadline + 1.0);
        assert!(second_generation > first_generation);
        assert!(!coordinator.note_cleanup_settled(first_generation));
        assert_eq!(coordinator.advance(deadline + 2.0), ShutdownAction::Wait);
        assert!(coordinator.note_cleanup_settled(second_generation));
        assert_eq!(
            coordinator.advance(deadline + 2.0),
            ShutdownAction::Approved
        );
    }

    #[test]
    fn repeated_begin_while_waiting_is_idempotent() {
        let mut coordinator = ShutdownCoordinator::new();
        let (generation, deadline) = coordinator.begin(ShutdownIntent::CloseWindow, 1.0);
        let (again, again_deadline) = coordinator.begin(ShutdownIntent::QuitApplication, 2.0);
        assert_eq!(generation, again);
        assert_eq!(deadline, again_deadline);
        assert_eq!(
            coordinator.snapshot().intent,
            Some(ShutdownIntent::CloseWindow)
        );
    }
}
