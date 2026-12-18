use std::fmt;

use crate::command::{CommandSequence, SessionGeneration};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RecordingDestination(String);

impl RecordingDestination {
    pub fn new(value: impl Into<String>) -> Result<Self, RecordingError> {
        let value = value.into();
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(RecordingError::EmptyDestination);
        }
        if trimmed.contains('\n') || trimmed.contains('\r') || trimmed.contains('\0') {
            return Err(RecordingError::InvalidDestination);
        }
        Ok(Self(trimmed.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RecordingDestination {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InvalidationCause {
    CalibrationChanged,
    SettingsChanged,
    DestinationChanged,
    SessionGenerationChanged,
    SessionEnded,
    HardwareTopologyChanged,
}

impl InvalidationCause {
    pub const fn name(self) -> &'static str {
        match self {
            Self::CalibrationChanged => "calibration_changed",
            Self::SettingsChanged => "settings_changed",
            Self::DestinationChanged => "destination_changed",
            Self::SessionGenerationChanged => "session_generation_changed",
            Self::SessionEnded => "session_ended",
            Self::HardwareTopologyChanged => "hardware_topology_changed",
        }
    }

    pub const fn code(self) -> u32 {
        match self {
            Self::CalibrationChanged => 1,
            Self::SettingsChanged => 2,
            Self::DestinationChanged => 3,
            Self::SessionGenerationChanged => 4,
            Self::SessionEnded => 5,
            Self::HardwareTopologyChanged => 6,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextChange {
    Calibration(u64),
    Settings(u64),
    Destination(u64),
    Session(SessionGeneration),
    SessionEnded,
    HardwareTopology,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrozenRecordingContext {
    session_generation: SessionGeneration,
    calibration_revision: u64,
    settings_revision: u64,
    destination_revision: u64,
}

impl FrozenRecordingContext {
    pub const fn new(
        session_generation: SessionGeneration,
        calibration_revision: u64,
        settings_revision: u64,
        destination_revision: u64,
    ) -> Self {
        Self {
            session_generation,
            calibration_revision,
            settings_revision,
            destination_revision,
        }
    }

    pub const fn session_generation(self) -> SessionGeneration {
        self.session_generation
    }

    pub const fn calibration_revision(self) -> u64 {
        self.calibration_revision
    }

    pub const fn settings_revision(self) -> u64 {
        self.settings_revision
    }

    pub const fn destination_revision(self) -> u64 {
        self.destination_revision
    }

    pub const fn drift(self, change: ContextChange) -> Option<InvalidationCause> {
        match change {
            ContextChange::Calibration(revision) => {
                if revision == self.calibration_revision {
                    None
                } else {
                    Some(InvalidationCause::CalibrationChanged)
                }
            }
            ContextChange::Settings(revision) => {
                if revision == self.settings_revision {
                    None
                } else {
                    Some(InvalidationCause::SettingsChanged)
                }
            }
            ContextChange::Destination(revision) => {
                if revision == self.destination_revision {
                    None
                } else {
                    Some(InvalidationCause::DestinationChanged)
                }
            }
            ContextChange::Session(generation) => {
                if generation.raw() == self.session_generation.raw() {
                    None
                } else {
                    Some(InvalidationCause::SessionGenerationChanged)
                }
            }
            ContextChange::SessionEnded => Some(InvalidationCause::SessionEnded),
            ContextChange::HardwareTopology => Some(InvalidationCause::HardwareTopologyChanged),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PreparationStep {
    CalibrateHotPixels,
    DarkenDisplays,
    ArmBench,
}

impl PreparationStep {
    pub const fn name(self) -> &'static str {
        match self {
            Self::CalibrateHotPixels => "calibrate_hot_pixels",
            Self::DarkenDisplays => "darken_displays",
            Self::ArmBench => "arm_bench",
        }
    }

    pub const fn code(self) -> u32 {
        match self {
            Self::CalibrateHotPixels => 1,
            Self::DarkenDisplays => 2,
            Self::ArmBench => 3,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PreparationRequirements {
    pub calibrate_hot_pixels: bool,
    pub darken_displays: bool,
    pub arm_bench: bool,
}

impl PreparationRequirements {
    pub const fn new(calibrate_hot_pixels: bool, darken_displays: bool, arm_bench: bool) -> Self {
        Self {
            calibrate_hot_pixels,
            darken_displays,
            arm_bench,
        }
    }

    pub const fn any(self) -> bool {
        self.calibrate_hot_pixels || self.darken_displays || self.arm_bench
    }

    pub const fn next_step(self, progress: PreparationProgress) -> Option<PreparationStep> {
        if self.calibrate_hot_pixels && !progress.hot_pixels {
            Some(PreparationStep::CalibrateHotPixels)
        } else if self.darken_displays && !progress.displays {
            Some(PreparationStep::DarkenDisplays)
        } else if self.arm_bench && !progress.bench {
            Some(PreparationStep::ArmBench)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PreparationProgress {
    pub hot_pixels: bool,
    pub displays: bool,
    pub bench: bool,
}

impl PreparationProgress {
    pub fn is_completed(&self, step: PreparationStep) -> bool {
        match step {
            PreparationStep::CalibrateHotPixels => self.hot_pixels,
            PreparationStep::DarkenDisplays => self.displays,
            PreparationStep::ArmBench => self.bench,
        }
    }

    pub fn mark(&mut self, step: PreparationStep) -> Result<(), PreparationError> {
        let slot = match step {
            PreparationStep::CalibrateHotPixels => &mut self.hot_pixels,
            PreparationStep::DarkenDisplays => &mut self.displays,
            PreparationStep::ArmBench => &mut self.bench,
        };
        if *slot {
            return Err(PreparationError::AlreadyCompleted { step });
        }
        *slot = true;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparationFailure {
    pub step: PreparationStep,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PreparationError {
    #[error("preparation step {step:?} was already completed")]
    AlreadyCompleted { step: PreparationStep },
    #[error("unexpected preparation step: expected {expected:?}, received {actual:?}")]
    UnexpectedStep {
        expected: Option<PreparationStep>,
        actual: PreparationStep,
    },
    #[error("preparation step {step:?} failed: {reason}")]
    Failed {
        step: PreparationStep,
        reason: String,
    },
    #[error("preparation step is not required")]
    NotRequired,
}

impl PreparationError {
    pub const fn code(&self) -> u32 {
        match self {
            Self::AlreadyCompleted { .. } => 1,
            Self::UnexpectedStep { .. } => 2,
            Self::Failed { .. } => 3,
            Self::NotRequired => 4,
        }
    }

    pub const fn is_retryable(&self) -> bool {
        match self {
            Self::Failed { .. } => true,
            Self::AlreadyCompleted { .. } | Self::UnexpectedStep { .. } | Self::NotRequired => {
                false
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparationTracker {
    requirements: PreparationRequirements,
    progress: PreparationProgress,
    failed: Option<PreparationFailure>,
}

impl PreparationTracker {
    pub fn new(requirements: PreparationRequirements) -> Self {
        Self {
            requirements,
            progress: PreparationProgress::default(),
            failed: None,
        }
    }

    pub const fn requirements(&self) -> PreparationRequirements {
        self.requirements
    }

    pub const fn progress(&self) -> PreparationProgress {
        self.progress
    }

    pub fn failure(&self) -> Option<&PreparationFailure> {
        self.failed.as_ref()
    }

    pub fn is_ready(&self) -> bool {
        self.failed.is_none() && self.requirements.next_step(self.progress).is_none()
    }

    pub fn next_step(&self) -> Option<PreparationStep> {
        if self.failed.is_some() {
            return None;
        }
        self.requirements.next_step(self.progress)
    }

    pub fn complete(&mut self, step: PreparationStep) -> Result<(), PreparationError> {
        if let Some(failure) = &self.failed {
            return Err(PreparationError::Failed {
                step: failure.step,
                reason: failure.reason.clone(),
            });
        }
        if self.progress.is_completed(step) {
            return Err(PreparationError::AlreadyCompleted { step });
        }
        let expected = self.requirements.next_step(self.progress);
        if expected != Some(step) {
            return Err(PreparationError::UnexpectedStep {
                expected,
                actual: step,
            });
        }
        self.progress.mark(step)
    }

    pub fn fail(&mut self, step: PreparationStep, reason: String) -> Result<(), PreparationError> {
        let expected = self.next_step();
        if expected != Some(step) {
            return Err(PreparationError::UnexpectedStep {
                expected,
                actual: step,
            });
        }
        self.failed = Some(PreparationFailure { step, reason });
        Ok(())
    }

    pub fn retry(&mut self) {
        self.failed = None;
    }

    pub fn set_requirements(&mut self, requirements: PreparationRequirements) {
        if self.requirements != requirements {
            self.requirements = requirements;
            self.progress = PreparationProgress::default();
            self.failed = None;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordingFailure {
    Rejected {
        sequence: CommandSequence,
        reason: String,
    },
    Invalidated {
        cause: InvalidationCause,
        sequence: Option<CommandSequence>,
    },
    PreparationFailed {
        step: PreparationStep,
        reason: String,
    },
    StaleCompletion {
        sequence: CommandSequence,
        generation: SessionGeneration,
    },
}

impl RecordingFailure {
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Rejected { .. } => "rejected",
            Self::Invalidated { .. } => "invalidated",
            Self::PreparationFailed { .. } => "preparation_failed",
            Self::StaleCompletion { .. } => "stale_completion",
        }
    }

    pub const fn code(&self) -> u32 {
        match self {
            Self::Rejected { .. } => 1,
            Self::Invalidated { .. } => 2,
            Self::PreparationFailed { .. } => 3,
            Self::StaleCompletion { .. } => 4,
        }
    }

    pub fn cause(&self) -> Option<InvalidationCause> {
        match self {
            Self::Invalidated { cause, .. } => Some(*cause),
            Self::Rejected { .. }
            | Self::PreparationFailed { .. }
            | Self::StaleCompletion { .. } => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordingPhase {
    Idle,
    Starting { destination: RecordingDestination },
    Recording { destination: RecordingDestination },
    Stopping { destination: RecordingDestination },
    Completed { destination: RecordingDestination },
    Failed(RecordingFailure),
}

impl RecordingPhase {
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Starting { .. } => "starting",
            Self::Recording { .. } => "recording",
            Self::Stopping { .. } => "stopping",
            Self::Completed { .. } => "completed",
            Self::Failed(_) => "failed",
        }
    }

    pub const fn is_pending(&self) -> bool {
        matches!(self, Self::Starting { .. } | Self::Stopping { .. })
    }

    pub const fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Starting { .. } | Self::Recording { .. } | Self::Stopping { .. }
        )
    }

    pub const fn is_recording(&self) -> bool {
        matches!(self, Self::Recording { .. })
    }

    pub fn can_start(&self) -> bool {
        matches!(self, Self::Idle | Self::Completed { .. } | Self::Failed(_))
    }

    pub fn destination(&self) -> Option<&RecordingDestination> {
        match self {
            Self::Starting { destination }
            | Self::Recording { destination }
            | Self::Stopping { destination }
            | Self::Completed { destination } => Some(destination),
            Self::Idle | Self::Failed(_) => None,
        }
    }

    pub const fn failure_code(&self) -> Option<u32> {
        match self {
            Self::Failed(failure) => Some(failure.code()),
            Self::Idle
            | Self::Starting { .. }
            | Self::Recording { .. }
            | Self::Stopping { .. }
            | Self::Completed { .. } => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RecordingError {
    #[error("recording destination is empty")]
    EmptyDestination,
    #[error("recording destination is invalid")]
    InvalidDestination,
    #[error("a recording command is pending")]
    AlreadyPending { phase: RecordingPhase },
    #[error("the recording phase does not allow this command")]
    InvalidPhase { phase: RecordingPhase },
    #[error("the recording completion belongs to a stale session")]
    StaleGeneration {
        expected: SessionGeneration,
        actual: SessionGeneration,
    },
    #[error("the recording completion has a stale sequence")]
    StaleSequence {
        expected: CommandSequence,
        actual: CommandSequence,
    },
    #[error("no recording command is pending")]
    MissingPending,
    #[error("the frozen recording context is missing")]
    MissingFrozenContext,
    #[error("the frozen recording context was invalidated")]
    ContextInvalidated(InvalidationCause),
}

impl RecordingError {
    pub const fn code(&self) -> u32 {
        match self {
            Self::EmptyDestination => 1,
            Self::InvalidDestination => 2,
            Self::AlreadyPending { .. } => 3,
            Self::InvalidPhase { .. } => 4,
            Self::StaleGeneration { .. } => 5,
            Self::StaleSequence { .. } => 6,
            Self::MissingPending => 7,
            Self::MissingFrozenContext => 8,
            Self::ContextInvalidated(_) => 9,
        }
    }

    pub const fn is_retryable(&self) -> bool {
        match self {
            Self::AlreadyPending { .. } => true,
            Self::EmptyDestination
            | Self::InvalidDestination
            | Self::InvalidPhase { .. }
            | Self::StaleGeneration { .. }
            | Self::StaleSequence { .. }
            | Self::MissingPending
            | Self::MissingFrozenContext
            | Self::ContextInvalidated(_) => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextInvalidation {
    pub cause: InvalidationCause,
    pub destination: Option<RecordingDestination>,
    pub pending_sequence: Option<CommandSequence>,
    pub was_recording: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingKind {
    Start,
    Stop,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingRecording {
    kind: PendingKind,
    sequence: CommandSequence,
    generation: SessionGeneration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingPolicy {
    phase: RecordingPhase,
    frozen: Option<FrozenRecordingContext>,
    pending: Option<PendingRecording>,
}

impl Default for RecordingPolicy {
    fn default() -> Self {
        Self::new()
    }
}

impl RecordingPolicy {
    pub const fn new() -> Self {
        Self {
            phase: RecordingPhase::Idle,
            frozen: None,
            pending: None,
        }
    }

    pub const fn phase(&self) -> &RecordingPhase {
        &self.phase
    }

    pub const fn frozen_context(&self) -> Option<FrozenRecordingContext> {
        self.frozen
    }

    pub const fn pending_sequence(&self) -> Option<CommandSequence> {
        match &self.pending {
            Some(pending) => Some(pending.sequence),
            None => None,
        }
    }

    pub const fn is_active(&self) -> bool {
        self.phase.is_active()
    }

    pub const fn is_recording(&self) -> bool {
        self.phase.is_recording()
    }

    fn match_pending(
        &self,
        kind: PendingKind,
        generation: SessionGeneration,
        sequence: CommandSequence,
    ) -> Result<(), RecordingError> {
        let Some(pending) = &self.pending else {
            return Err(RecordingError::MissingPending);
        };
        if pending.kind != kind {
            return Err(RecordingError::InvalidPhase {
                phase: self.phase.clone(),
            });
        }
        if pending.generation != generation {
            return Err(RecordingError::StaleGeneration {
                expected: pending.generation,
                actual: generation,
            });
        }
        let session_matches = self
            .frozen
            .is_some_and(|frozen| frozen.session_generation() == generation);
        if !session_matches {
            return Err(RecordingError::StaleGeneration {
                expected: self
                    .frozen
                    .map(|frozen| frozen.session_generation())
                    .unwrap_or(generation),
                actual: generation,
            });
        }
        if pending.sequence != sequence {
            return Err(RecordingError::StaleSequence {
                expected: pending.sequence,
                actual: sequence,
            });
        }
        Ok(())
    }

    pub fn request_start(
        &mut self,
        generation: SessionGeneration,
        sequence: CommandSequence,
        context: FrozenRecordingContext,
        destination: RecordingDestination,
    ) -> Result<(), RecordingError> {
        if self.pending.is_some() || self.phase.is_pending() {
            return Err(RecordingError::AlreadyPending {
                phase: self.phase.clone(),
            });
        }
        if !self.phase.can_start() {
            return Err(RecordingError::InvalidPhase {
                phase: self.phase.clone(),
            });
        }
        if context.session_generation() != generation {
            return Err(RecordingError::StaleGeneration {
                expected: context.session_generation(),
                actual: generation,
            });
        }
        self.frozen = Some(context);
        self.phase = RecordingPhase::Starting {
            destination: destination.clone(),
        };
        self.pending = Some(PendingRecording {
            kind: PendingKind::Start,
            sequence,
            generation,
        });
        Ok(())
    }

    pub fn confirm_start(
        &mut self,
        generation: SessionGeneration,
        sequence: CommandSequence,
    ) -> Result<FrozenRecordingContext, RecordingError> {
        self.match_pending(PendingKind::Start, generation, sequence)?;
        let frozen = self.frozen.ok_or(RecordingError::MissingFrozenContext)?;
        let destination = match &self.phase {
            RecordingPhase::Starting { destination } => destination.clone(),
            phase => {
                return Err(RecordingError::InvalidPhase {
                    phase: phase.clone(),
                });
            }
        };
        self.pending = None;
        self.phase = RecordingPhase::Recording { destination };
        Ok(frozen)
    }

    pub fn reject_start(
        &mut self,
        generation: SessionGeneration,
        sequence: CommandSequence,
        reason: String,
    ) -> Result<RecordingFailure, RecordingError> {
        self.match_pending(PendingKind::Start, generation, sequence)?;
        self.pending = None;
        self.frozen = None;
        let failure = RecordingFailure::Rejected { sequence, reason };
        self.phase = RecordingPhase::Failed(failure.clone());
        Ok(failure)
    }

    pub fn request_stop(
        &mut self,
        generation: SessionGeneration,
        sequence: CommandSequence,
    ) -> Result<(), RecordingError> {
        if self.pending.is_some() || self.phase.is_pending() {
            return Err(RecordingError::AlreadyPending {
                phase: self.phase.clone(),
            });
        }
        let destination = match &self.phase {
            RecordingPhase::Recording { destination } => destination.clone(),
            phase => {
                return Err(RecordingError::InvalidPhase {
                    phase: phase.clone(),
                });
            }
        };
        let frozen = self.frozen.ok_or(RecordingError::MissingFrozenContext)?;
        if frozen.session_generation() != generation {
            return Err(RecordingError::StaleGeneration {
                expected: frozen.session_generation(),
                actual: generation,
            });
        }
        self.phase = RecordingPhase::Stopping { destination };
        self.pending = Some(PendingRecording {
            kind: PendingKind::Stop,
            sequence,
            generation,
        });
        Ok(())
    }

    pub fn confirm_stop(
        &mut self,
        generation: SessionGeneration,
        sequence: CommandSequence,
    ) -> Result<RecordingDestination, RecordingError> {
        self.match_pending(PendingKind::Stop, generation, sequence)?;
        let destination = match &self.phase {
            RecordingPhase::Stopping { destination } => destination.clone(),
            phase => {
                return Err(RecordingError::InvalidPhase {
                    phase: phase.clone(),
                });
            }
        };
        self.pending = None;
        self.frozen = None;
        self.phase = RecordingPhase::Completed {
            destination: destination.clone(),
        };
        Ok(destination)
    }

    pub fn reject_stop(
        &mut self,
        generation: SessionGeneration,
        sequence: CommandSequence,
    ) -> Result<RecordingDestination, RecordingError> {
        self.match_pending(PendingKind::Stop, generation, sequence)?;
        let destination = match &self.phase {
            RecordingPhase::Stopping { destination } => destination.clone(),
            phase => {
                return Err(RecordingError::InvalidPhase {
                    phase: phase.clone(),
                });
            }
        };
        self.pending = None;
        self.phase = RecordingPhase::Recording {
            destination: destination.clone(),
        };
        Ok(destination)
    }

    pub fn observe_context(&mut self, change: ContextChange) -> Option<ContextInvalidation> {
        let frozen = self.frozen?;
        let cause = frozen.drift(change)?;
        let destination = self.phase.destination().cloned();
        let was_recording = self.phase.is_recording();
        let pending_sequence = self.pending.take().map(|pending| pending.sequence);
        self.frozen = None;
        self.phase = RecordingPhase::Failed(RecordingFailure::Invalidated {
            cause,
            sequence: pending_sequence,
        });
        Some(ContextInvalidation {
            cause,
            destination,
            pending_sequence,
            was_recording,
        })
    }

    pub fn observe_active(
        &mut self,
        generation: SessionGeneration,
        context: FrozenRecordingContext,
        destination: RecordingDestination,
    ) -> Result<(), RecordingError> {
        if self.pending.is_some() || self.phase.is_pending() {
            return Err(RecordingError::AlreadyPending {
                phase: self.phase.clone(),
            });
        }
        if !matches!(
            self.phase,
            RecordingPhase::Idle | RecordingPhase::Completed { .. }
        ) {
            return Err(RecordingError::InvalidPhase {
                phase: self.phase.clone(),
            });
        }
        if context.session_generation() != generation {
            return Err(RecordingError::StaleGeneration {
                expected: context.session_generation(),
                actual: generation,
            });
        }
        self.frozen = Some(context);
        self.phase = RecordingPhase::Recording { destination };
        Ok(())
    }

    pub fn fail_preparation(&mut self, step: PreparationStep, reason: String) -> bool {
        if self.pending.is_some() || self.phase.is_active() {
            return false;
        }
        self.frozen = None;
        self.phase = RecordingPhase::Failed(RecordingFailure::PreparationFailed { step, reason });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ContextChange, FrozenRecordingContext, InvalidationCause, PreparationError,
        PreparationRequirements, PreparationStep, PreparationTracker, RecordingDestination,
        RecordingError, RecordingFailure, RecordingPhase, RecordingPolicy,
    };
    use crate::command::{CommandSequence, SessionGeneration};

    fn destination() -> RecordingDestination {
        RecordingDestination::new("recordings/session-a").unwrap()
    }

    fn context(generation: u64) -> FrozenRecordingContext {
        FrozenRecordingContext::new(SessionGeneration::new(generation), 4, 9, 1)
    }

    #[test]
    fn destination_validation_rejects_empty_and_control_values() {
        assert_eq!(
            RecordingDestination::new("   "),
            Err(RecordingError::EmptyDestination)
        );
        assert_eq!(
            RecordingDestination::new("a\nb"),
            Err(RecordingError::InvalidDestination)
        );
        assert_eq!(destination().as_str(), "recordings/session-a");
    }

    #[test]
    fn start_requires_confirmation_and_freezes_context() {
        let generation = SessionGeneration::new(7);
        let mut policy = RecordingPolicy::new();
        policy
            .request_start(
                generation,
                CommandSequence::new(1),
                context(7),
                destination(),
            )
            .unwrap();
        assert_eq!(policy.phase().name(), "starting");
        assert_eq!(policy.frozen_context(), Some(context(7)));
        assert!(policy.is_active());
        assert_eq!(
            policy
                .request_start(
                    generation,
                    CommandSequence::new(2),
                    context(7),
                    destination(),
                )
                .unwrap_err(),
            RecordingError::AlreadyPending {
                phase: RecordingPhase::Starting {
                    destination: destination(),
                }
            }
        );
        let frozen = policy
            .confirm_start(generation, CommandSequence::new(1))
            .unwrap();
        assert_eq!(frozen, context(7));
        assert_eq!(policy.phase().name(), "recording");
        assert_eq!(policy.pending_sequence(), None);
        assert_eq!(
            policy
                .confirm_start(generation, CommandSequence::new(1))
                .unwrap_err(),
            RecordingError::MissingPending
        );
    }

    #[test]
    fn stale_generation_and_sequence_completions_are_rejected_without_state_change() {
        let generation = SessionGeneration::new(7);
        let mut policy = RecordingPolicy::new();
        policy
            .request_start(
                generation,
                CommandSequence::new(5),
                context(7),
                destination(),
            )
            .unwrap();
        let before = policy.clone();
        assert_eq!(
            policy
                .confirm_start(SessionGeneration::new(6), CommandSequence::new(5))
                .unwrap_err(),
            RecordingError::StaleGeneration {
                expected: generation,
                actual: SessionGeneration::new(6),
            }
        );
        assert_eq!(policy, before);
        assert_eq!(
            policy
                .confirm_start(generation, CommandSequence::new(4))
                .unwrap_err(),
            RecordingError::StaleSequence {
                expected: CommandSequence::new(5),
                actual: CommandSequence::new(4),
            }
        );
        assert_eq!(policy, before);
    }

    #[test]
    fn frozen_context_detects_calibration_settings_session_and_topology_drift() {
        let generation = SessionGeneration::new(7);
        let mut policy = RecordingPolicy::new();
        policy
            .request_start(
                generation,
                CommandSequence::new(1),
                context(7),
                destination(),
            )
            .unwrap();
        policy
            .confirm_start(generation, CommandSequence::new(1))
            .unwrap();
        assert_eq!(policy.observe_context(ContextChange::Calibration(4)), None);
        assert_eq!(policy.observe_context(ContextChange::Settings(9)), None);
        assert_eq!(
            policy.observe_context(ContextChange::Session(SessionGeneration::new(7))),
            None
        );
        assert_eq!(
            policy.observe_context(ContextChange::Calibration(5)),
            Some(super::ContextInvalidation {
                cause: InvalidationCause::CalibrationChanged,
                destination: Some(destination()),
                pending_sequence: None,
                was_recording: true,
            })
        );
        assert_eq!(policy.frozen_context(), None);
        assert!(matches!(
            policy.phase(),
            RecordingPhase::Failed(RecordingFailure::Invalidated {
                cause: InvalidationCause::CalibrationChanged,
                sequence: None,
            })
        ));
        assert!(!policy.is_active());
        assert_eq!(policy.observe_context(ContextChange::Settings(10)), None);
    }

    #[test]
    fn stop_rejection_preserves_recording_and_confirmation_completes() {
        let generation = SessionGeneration::new(7);
        let mut policy = RecordingPolicy::new();
        policy
            .request_start(
                generation,
                CommandSequence::new(1),
                context(7),
                destination(),
            )
            .unwrap();
        policy
            .confirm_start(generation, CommandSequence::new(1))
            .unwrap();
        policy
            .request_stop(generation, CommandSequence::new(2))
            .unwrap();
        assert_eq!(policy.phase().name(), "stopping");
        assert_eq!(
            policy
                .request_stop(generation, CommandSequence::new(3))
                .unwrap_err(),
            RecordingError::AlreadyPending {
                phase: RecordingPhase::Stopping {
                    destination: destination(),
                }
            }
        );
        policy
            .reject_stop(generation, CommandSequence::new(2))
            .unwrap();
        assert_eq!(
            policy.phase(),
            &RecordingPhase::Recording {
                destination: destination()
            }
        );
        assert_eq!(policy.frozen_context(), Some(context(7)));
        policy
            .request_stop(generation, CommandSequence::new(3))
            .unwrap();
        assert_eq!(
            policy
                .confirm_stop(generation, CommandSequence::new(3))
                .unwrap(),
            destination()
        );
        assert_eq!(
            policy.phase(),
            &RecordingPhase::Completed {
                destination: destination()
            }
        );
        assert_eq!(policy.frozen_context(), None);
    }

    #[test]
    fn start_rejection_surfaces_typed_failure_and_allows_explicit_retry() {
        let generation = SessionGeneration::new(7);
        let mut policy = RecordingPolicy::new();
        policy
            .request_start(
                generation,
                CommandSequence::new(1),
                context(7),
                destination(),
            )
            .unwrap();
        let failure = policy
            .reject_start(generation, CommandSequence::new(1), "busy".into())
            .unwrap();
        assert_eq!(failure.name(), "rejected");
        assert!(matches!(
            policy.phase(),
            RecordingPhase::Failed(RecordingFailure::Rejected { .. })
        ));
        assert_eq!(policy.frozen_context(), None);
        policy
            .request_start(
                generation,
                CommandSequence::new(2),
                context(7),
                destination(),
            )
            .unwrap();
    }

    #[test]
    fn preparation_requires_steps_in_order_and_failure_blocks_until_retry() {
        let requirements = PreparationRequirements::new(true, true, true);
        let mut tracker = PreparationTracker::new(requirements);
        assert!(!tracker.is_ready());
        assert_eq!(
            tracker.next_step(),
            Some(PreparationStep::CalibrateHotPixels)
        );
        assert_eq!(
            tracker.complete(PreparationStep::DarkenDisplays),
            Err(PreparationError::UnexpectedStep {
                expected: Some(PreparationStep::CalibrateHotPixels),
                actual: PreparationStep::DarkenDisplays,
            })
        );
        tracker
            .complete(PreparationStep::CalibrateHotPixels)
            .unwrap();
        assert_eq!(
            tracker.complete(PreparationStep::CalibrateHotPixels),
            Err(PreparationError::AlreadyCompleted {
                step: PreparationStep::CalibrateHotPixels
            })
        );
        tracker.complete(PreparationStep::DarkenDisplays).unwrap();
        tracker
            .fail(PreparationStep::ArmBench, "scope unavailable".into())
            .unwrap();
        assert!(!tracker.is_ready());
        assert_eq!(tracker.next_step(), None);
        assert_eq!(
            tracker.complete(PreparationStep::ArmBench),
            Err(PreparationError::Failed {
                step: PreparationStep::ArmBench,
                reason: "scope unavailable".into(),
            })
        );
        tracker.retry();
        tracker.complete(PreparationStep::ArmBench).unwrap();
        assert!(tracker.is_ready());
        tracker.set_requirements(PreparationRequirements::new(false, true, false));
        assert!(!tracker.is_ready());
        assert_eq!(tracker.next_step(), Some(PreparationStep::DarkenDisplays));
    }

    #[test]
    fn preparation_failure_marks_recording_failed_only_when_idle() {
        let mut policy = RecordingPolicy::new();
        assert!(policy.fail_preparation(PreparationStep::CalibrateHotPixels, "sensor busy".into()));
        assert!(matches!(
            policy.phase(),
            RecordingPhase::Failed(RecordingFailure::PreparationFailed { .. })
        ));
        policy
            .request_start(
                SessionGeneration::new(2),
                CommandSequence::new(1),
                context(2),
                destination(),
            )
            .unwrap();
        assert!(
            !policy.fail_preparation(PreparationStep::CalibrateHotPixels, "sensor busy".into())
        );
    }
}
