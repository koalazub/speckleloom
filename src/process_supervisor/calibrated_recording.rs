use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalibratedRecordingStage {
    Idle,
    Baseline,
    Apply,
    Reopen,
    Verification,
    RecordingStart,
    Completed,
    Failed,
    Cancelled,
}

impl CalibratedRecordingStage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Baseline => "Hot-pixel baseline",
            Self::Apply => "Mask application",
            Self::Reopen => "Camera reopen",
            Self::Verification => "Post-mask verification",
            Self::RecordingStart => "Recording start",
            Self::Completed => "Recording start submitted",
            Self::Failed => "Failed",
            Self::Cancelled => "Cancelled",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalibratedRecordingFailureStage {
    Baseline,
    MaskSelection,
    Apply,
    Reopen,
    Verification,
    RecordingStart,
}

impl CalibratedRecordingFailureStage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Baseline => "Hot-pixel baseline",
            Self::MaskSelection => "Mask selection",
            Self::Apply => "Mask application",
            Self::Reopen => "Camera reopen",
            Self::Verification => "Post-mask verification",
            Self::RecordingStart => "Recording start",
        }
    }

    pub(super) fn from_stage(stage: CalibratedRecordingStage) -> Option<Self> {
        match stage {
            CalibratedRecordingStage::Baseline => Some(Self::Baseline),
            CalibratedRecordingStage::Apply => Some(Self::Apply),
            CalibratedRecordingStage::Reopen => Some(Self::Reopen),
            CalibratedRecordingStage::Verification => Some(Self::Verification),
            CalibratedRecordingStage::RecordingStart => Some(Self::RecordingStart),
            CalibratedRecordingStage::Idle
            | CalibratedRecordingStage::Completed
            | CalibratedRecordingStage::Failed
            | CalibratedRecordingStage::Cancelled => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CalibratedRecordingFailureReason {
    SourceNotReady,
    ProfileUnavailable,
    BaselineCommandFailed,
    BaselineReportMissing,
    BaselineReportStale {
        report_generation: u64,
        requested_generation: u64,
    },
    BaselineReportStatus(capture_protocol::wire::HotPixelBaselineStatus),
    BaselineCancelled(HotPixelBaselineCancellationReason),
    NoCandidates,
    NoSelectedPixels,
    SelectedPixelAbsent,
    SelectionExceedsMask,
    MaskProfile(PixelMaskProfileError),
    MaskWordCount {
        expected: usize,
        actual: usize,
    },
    ConfigurationUnavailable,
    ConfigurationInvalid,
    ConfigurationSuperseded,
    ConfigurationRejected,
    ConfigurationNotAcknowledged,
    CalibrationUnavailable,
    CalibrationInvalidated(HotPixelCalibrationInvalidationReason),
    CalibrationRecordMissing,
    SessionGenerationChanged {
        expected: u64,
        observed: u64,
    },
    ReopenRejected,
    ReopenNotAcknowledged,
    FreshSessionMissing,
    VerificationNotRequested,
    VerificationCommandFailed,
    VerificationReportMissing,
    VerificationReportStale {
        report_generation: u64,
        requested_generation: u64,
    },
    VerificationReportStatus(capture_protocol::wire::HotPixelBaselineStatus),
    VerificationCancelled(HotPixelBaselineCancellationReason),
    VerificationNotCurrent,
    CalibrationNotCurrent,
    AppliedMaskMismatch,
    RecordingDestinationUsed,
    RecordingContextChanged,
    RecordingLocked,
    RecordingRejected,
}

impl CalibratedRecordingFailureReason {
    pub fn copy(&self) -> String {
        match self {
            Self::SourceNotReady => "the camera source is not ready".into(),
            Self::ProfileUnavailable => {
                "the active camera did not provide a usable hot-pixel profile".into()
            }
            Self::BaselineCommandFailed => "the baseline command or report failed".into(),
            Self::BaselineReportMissing => "the bounded baseline finished without a report".into(),
            Self::BaselineReportStale {
                report_generation,
                requested_generation,
            } => format!(
                "baseline generation {report_generation} does not belong to requested generation {requested_generation}"
            ),
            Self::BaselineReportStatus(status) => {
                format!(
                    "the baseline reported {} instead of a completed window",
                    hot_pixel_baseline_status_copy(*status)
                )
            }
            Self::BaselineCancelled(reason) => {
                format!("the baseline was cancelled because {}", reason.copy())
            }
            Self::NoCandidates => {
                "the baseline completed without any candidate pixel to mask".into()
            }
            Self::NoSelectedPixels => "no hot-pixel slot was selected".into(),
            Self::SelectedPixelAbsent => {
                "a selected pixel is absent from the completed baseline".into()
            }
            Self::SelectionExceedsMask => {
                "the selected pixels exceed the active mask entry limit".into()
            }
            Self::MaskProfile(error) => {
                format!("the active pixel-mask profile rejected the mask: {error}")
            }
            Self::MaskWordCount { expected, actual } => {
                format!("the pixel mask has {actual} words; the profile requires {expected}")
            }
            Self::ConfigurationUnavailable => {
                "the active camera configuration is unavailable".into()
            }
            Self::ConfigurationInvalid => "the camera configuration for the mask is invalid".into(),
            Self::ConfigurationSuperseded => {
                "another camera configuration request replaced the flow request".into()
            }
            Self::ConfigurationRejected => "the camera rejected the configuration request".into(),
            Self::ConfigurationNotAcknowledged => {
                "the camera did not acknowledge the configuration request".into()
            }
            Self::CalibrationUnavailable => "the session calibration is unavailable".into(),
            Self::CalibrationInvalidated(reason) => {
                format!(
                    "the session calibration was invalidated because {}",
                    reason.copy()
                )
            }
            Self::CalibrationRecordMissing => "the session calibration record is missing".into(),
            Self::SessionGenerationChanged { expected, observed } => {
                format!("the camera session changed from generation {expected} to {observed}")
            }
            Self::ReopenRejected => "the camera rejected the reopen request".into(),
            Self::ReopenNotAcknowledged => {
                "the camera did not acknowledge a fresh session after the reopen".into()
            }
            Self::FreshSessionMissing => {
                "no fresh camera session was established after the reopen".into()
            }
            Self::VerificationNotRequested => {
                "post-mask verification was not requested, so the calibration is not current".into()
            }
            Self::VerificationCommandFailed => {
                "the verification baseline command or report failed".into()
            }
            Self::VerificationReportMissing => {
                "the verification baseline finished without a report".into()
            }
            Self::VerificationReportStale {
                report_generation,
                requested_generation,
            } => format!(
                "verification generation {report_generation} does not belong to requested generation {requested_generation}"
            ),
            Self::VerificationReportStatus(status) => {
                format!(
                    "the verification reported {} instead of a completed window",
                    hot_pixel_baseline_status_copy(*status)
                )
            }
            Self::VerificationCancelled(reason) => {
                format!(
                    "the verification baseline was cancelled because {}",
                    reason.copy()
                )
            }
            Self::VerificationNotCurrent => {
                "the post-mask report does not describe the active session and applied mask".into()
            }
            Self::CalibrationNotCurrent => {
                "the session calibration is not current for the active camera session".into()
            }
            Self::AppliedMaskMismatch => {
                "the active camera mask no longer matches the applied calibration mask".into()
            }
            Self::RecordingDestinationUsed => {
                "the preserved recording destination was already used".into()
            }
            Self::RecordingContextChanged => {
                "the recording context changed during the calibration flow".into()
            }
            Self::RecordingLocked => "recording is not confirmed idle".into(),
            Self::RecordingRejected => "the recording start was rejected".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalibratedRecordingFailure {
    pub stage: CalibratedRecordingFailureStage,
    pub reason: CalibratedRecordingFailureReason,
    pub detail: String,
}

impl CalibratedRecordingFailure {
    pub fn copy(&self) -> String {
        let reason = self.reason.copy();
        if self.detail.is_empty() {
            format!("{} stopped: {reason}.", self.stage.label())
        } else {
            format!(
                "{} stopped: {reason} ({}).",
                self.stage.label(),
                self.detail
            )
        }
    }
}

impl Display for CalibratedRecordingFailure {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.copy())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalibratedRecordingCancellationReason {
    OperatorRequested,
    SourceNotReady,
}

impl CalibratedRecordingCancellationReason {
    pub fn copy(self) -> &'static str {
        match self {
            Self::OperatorRequested => "the operator cancelled the calibration flow",
            Self::SourceNotReady => "the camera source stopped being ready",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalibratedRecordingCancellation {
    pub stage: CalibratedRecordingFailureStage,
    pub reason: CalibratedRecordingCancellationReason,
}

impl CalibratedRecordingCancellation {
    pub fn copy(&self) -> String {
        format!(
            "{} cancelled because {}. Recording was not started.",
            self.stage.label(),
            self.reason.copy()
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum HotPixelMaskSelection {
    #[default]
    Dominant,
    Detected,
    Selected(BTreeSet<(u16, u16)>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalibratedRecordingMask {
    pub baseline_generation: u64,
    pub selected_slots: Vec<HotPixelCalibrationSlot>,
    pub words: Vec<u64>,
    pub profile: HotPixelProfile,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CalibratedRecordingPlan {
    pub destination: String,
    pub accumulation_ms: u32,
    pub recording_context: RecordingContext,
    pub selection: HotPixelMaskSelection,
    pub verify_post_mask: bool,
    pub start_recording: bool,
    pub session_generation: u64,
    pub profile: HotPixelProfile,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CalibratedRequest {
    session_generation: u64,
    request_id: u64,
}

impl CalibratedRequest {
    pub fn new(session_generation: u64, request_id: u64) -> Self {
        Self {
            session_generation,
            request_id,
        }
    }

    fn matches_pending(self, pending: (u64, u64)) -> bool {
        pending == (self.session_generation, self.request_id)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CalibratedRecordingPhase {
    BaselineRequested,
    BaselineMeasuring {
        generation: u64,
        started_at: Instant,
    },
    BaselineStopping {
        generation: u64,
    },
    ApplySubmitted {
        request: CalibratedRequest,
        mask: CalibratedRecordingMask,
    },
    ReopenSubmitted {
        request: CalibratedRequest,
        mask: CalibratedRecordingMask,
    },
    VerificationMeasuring {
        generation: u64,
        started_at: Instant,
        mask: CalibratedRecordingMask,
    },
    VerificationStopping {
        generation: u64,
        mask: CalibratedRecordingMask,
    },
    RecordingStart {
        mask: CalibratedRecordingMask,
    },
}

impl CalibratedRecordingPhase {
    fn stage(&self) -> CalibratedRecordingStage {
        match self {
            Self::BaselineRequested
            | Self::BaselineMeasuring { .. }
            | Self::BaselineStopping { .. } => CalibratedRecordingStage::Baseline,
            Self::ApplySubmitted { .. } => CalibratedRecordingStage::Apply,
            Self::ReopenSubmitted { .. } => CalibratedRecordingStage::Reopen,
            Self::VerificationMeasuring { .. } | Self::VerificationStopping { .. } => {
                CalibratedRecordingStage::Verification
            }
            Self::RecordingStart { .. } => CalibratedRecordingStage::RecordingStart,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CalibratedRecordingOutcome {
    Completed { mask: CalibratedRecordingMask },
    Failed(CalibratedRecordingFailure),
    Cancelled(CalibratedRecordingCancellation),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum CalibratedRecordingState {
    #[default]
    Idle,
    Active {
        plan: CalibratedRecordingPlan,
        phase: CalibratedRecordingPhase,
    },
    Terminal {
        plan: CalibratedRecordingPlan,
        outcome: CalibratedRecordingOutcome,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalibratedRecordingTransitionError {
    NotActive,
    InvalidTransition(CalibratedRecordingStage),
}

impl std::fmt::Display for CalibratedRecordingTransitionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotActive => formatter.write_str("calibrated recording is not active"),
            Self::InvalidTransition(stage) => {
                write!(
                    formatter,
                    "invalid calibrated recording transition from {}",
                    stage.label()
                )
            }
        }
    }
}

impl std::error::Error for CalibratedRecordingTransitionError {}

impl CalibratedRecordingState {
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Active { .. })
    }

    pub fn plan(&self) -> Option<&CalibratedRecordingPlan> {
        match self {
            Self::Idle => None,
            Self::Active { plan, .. } | Self::Terminal { plan, .. } => Some(plan),
        }
    }

    pub fn stage(&self) -> CalibratedRecordingStage {
        match self {
            Self::Idle => CalibratedRecordingStage::Idle,
            Self::Active { phase, .. } => phase.stage(),
            Self::Terminal { outcome, .. } => match outcome {
                CalibratedRecordingOutcome::Completed { .. } => CalibratedRecordingStage::Completed,
                CalibratedRecordingOutcome::Failed(_) => CalibratedRecordingStage::Failed,
                CalibratedRecordingOutcome::Cancelled(_) => CalibratedRecordingStage::Cancelled,
            },
        }
    }

    pub fn failure(&self) -> Option<&CalibratedRecordingFailure> {
        match self {
            Self::Terminal {
                outcome: CalibratedRecordingOutcome::Failed(failure),
                ..
            } => Some(failure),
            _ => None,
        }
    }

    pub fn cancellation(&self) -> Option<&CalibratedRecordingCancellation> {
        match self {
            Self::Terminal {
                outcome: CalibratedRecordingOutcome::Cancelled(cancellation),
                ..
            } => Some(cancellation),
            _ => None,
        }
    }

    pub fn mask(&self) -> Option<&CalibratedRecordingMask> {
        match self {
            Self::Idle => None,
            Self::Active { phase, .. } => match phase {
                CalibratedRecordingPhase::ApplySubmitted { mask, .. }
                | CalibratedRecordingPhase::ReopenSubmitted { mask, .. }
                | CalibratedRecordingPhase::VerificationMeasuring { mask, .. }
                | CalibratedRecordingPhase::VerificationStopping { mask, .. }
                | CalibratedRecordingPhase::RecordingStart { mask } => Some(mask),
                CalibratedRecordingPhase::BaselineRequested
                | CalibratedRecordingPhase::BaselineMeasuring { .. }
                | CalibratedRecordingPhase::BaselineStopping { .. } => None,
            },
            Self::Terminal { outcome, .. } => match outcome {
                CalibratedRecordingOutcome::Completed { mask } => Some(mask),
                CalibratedRecordingOutcome::Failed(_)
                | CalibratedRecordingOutcome::Cancelled(_) => None,
            },
        }
    }

    pub fn baseline_generation(&self) -> Option<u64> {
        match self {
            Self::Active {
                phase:
                    CalibratedRecordingPhase::BaselineMeasuring { generation, .. }
                    | CalibratedRecordingPhase::BaselineStopping { generation },
                ..
            } => Some(*generation),
            _ => None,
        }
    }

    pub fn verification_generation(&self) -> Option<u64> {
        match self {
            Self::Active {
                phase:
                    CalibratedRecordingPhase::VerificationMeasuring { generation, .. }
                    | CalibratedRecordingPhase::VerificationStopping { generation, .. },
                ..
            } => Some(*generation),
            _ => None,
        }
    }

    pub fn baseline_deadline(&self) -> Option<(u64, Duration)> {
        let Self::Active { plan, phase } = self else {
            return None;
        };
        match phase {
            CalibratedRecordingPhase::BaselineMeasuring {
                generation,
                started_at,
            }
            | CalibratedRecordingPhase::VerificationMeasuring {
                generation,
                started_at,
                ..
            } => Some((
                *generation,
                plan.profile
                    .detection
                    .baseline_window
                    .saturating_sub(started_at.elapsed()),
            )),
            _ => None,
        }
    }

    pub fn preserve(plan: CalibratedRecordingPlan) -> Self {
        Self::Active {
            plan,
            phase: CalibratedRecordingPhase::BaselineRequested,
        }
    }

    pub fn begin_baseline(
        &mut self,
        generation: u64,
        started_at: Instant,
    ) -> Result<(), CalibratedRecordingTransitionError> {
        let Self::Active { phase, .. } = self else {
            return Err(CalibratedRecordingTransitionError::NotActive);
        };
        if !matches!(phase, CalibratedRecordingPhase::BaselineRequested) {
            return Err(CalibratedRecordingTransitionError::InvalidTransition(
                phase.stage(),
            ));
        }
        *phase = CalibratedRecordingPhase::BaselineMeasuring {
            generation,
            started_at,
        };
        Ok(())
    }

    pub fn request_stop(
        &mut self,
        generation: u64,
    ) -> Result<(), CalibratedRecordingTransitionError> {
        let Self::Active { phase, .. } = self else {
            return Err(CalibratedRecordingTransitionError::NotActive);
        };
        match phase {
            CalibratedRecordingPhase::BaselineMeasuring {
                generation: active, ..
            } if *active == generation => {
                *phase = CalibratedRecordingPhase::BaselineStopping { generation };
                Ok(())
            }
            CalibratedRecordingPhase::BaselineStopping { generation: active }
                if *active == generation =>
            {
                Ok(())
            }
            CalibratedRecordingPhase::VerificationMeasuring {
                generation: active,
                mask,
                ..
            } if *active == generation => {
                *phase = CalibratedRecordingPhase::VerificationStopping {
                    generation,
                    mask: mask.clone(),
                };
                Ok(())
            }
            CalibratedRecordingPhase::VerificationStopping {
                generation: active, ..
            } if *active == generation => Ok(()),
            _ => Err(CalibratedRecordingTransitionError::InvalidTransition(
                phase.stage(),
            )),
        }
    }

    pub fn submit_mask_apply(
        &mut self,
        request: CalibratedRequest,
        mask: CalibratedRecordingMask,
    ) -> Result<(), CalibratedRecordingTransitionError> {
        let Self::Active { phase, .. } = self else {
            return Err(CalibratedRecordingTransitionError::NotActive);
        };
        if !matches!(
            phase,
            CalibratedRecordingPhase::BaselineRequested
                | CalibratedRecordingPhase::BaselineMeasuring { .. }
                | CalibratedRecordingPhase::BaselineStopping { .. }
        ) {
            return Err(CalibratedRecordingTransitionError::InvalidTransition(
                phase.stage(),
            ));
        }
        *phase = CalibratedRecordingPhase::ApplySubmitted { request, mask };
        Ok(())
    }

    pub fn submit_reopen(
        &mut self,
        request: CalibratedRequest,
    ) -> Result<(), CalibratedRecordingTransitionError> {
        let Self::Active { phase, .. } = self else {
            return Err(CalibratedRecordingTransitionError::NotActive);
        };
        let CalibratedRecordingPhase::ApplySubmitted { mask, .. } = phase else {
            return Err(CalibratedRecordingTransitionError::InvalidTransition(
                phase.stage(),
            ));
        };
        let mask = mask.clone();
        *phase = CalibratedRecordingPhase::ReopenSubmitted { request, mask };
        Ok(())
    }

    pub fn begin_verification(
        &mut self,
        generation: u64,
        started_at: Instant,
    ) -> Result<(), CalibratedRecordingTransitionError> {
        let Self::Active { phase, .. } = self else {
            return Err(CalibratedRecordingTransitionError::NotActive);
        };
        let CalibratedRecordingPhase::ReopenSubmitted { mask, .. } = phase else {
            return Err(CalibratedRecordingTransitionError::InvalidTransition(
                phase.stage(),
            ));
        };
        let mask = mask.clone();
        *phase = CalibratedRecordingPhase::VerificationMeasuring {
            generation,
            started_at,
            mask,
        };
        Ok(())
    }

    pub fn begin_recording_start(&mut self) -> Result<(), CalibratedRecordingTransitionError> {
        let Self::Active { phase, .. } = self else {
            return Err(CalibratedRecordingTransitionError::NotActive);
        };
        let mask = match phase {
            CalibratedRecordingPhase::VerificationMeasuring { mask, .. }
            | CalibratedRecordingPhase::VerificationStopping { mask, .. } => mask.clone(),
            _ => {
                return Err(CalibratedRecordingTransitionError::InvalidTransition(
                    phase.stage(),
                ));
            }
        };
        *phase = CalibratedRecordingPhase::RecordingStart { mask };
        Ok(())
    }

    pub fn complete_verification(&mut self) -> Result<(), CalibratedRecordingTransitionError> {
        let Self::Active { plan, phase } = self else {
            return Err(CalibratedRecordingTransitionError::NotActive);
        };
        let mask = match phase {
            CalibratedRecordingPhase::VerificationMeasuring { mask, .. }
            | CalibratedRecordingPhase::VerificationStopping { mask, .. } => mask.clone(),
            _ => {
                return Err(CalibratedRecordingTransitionError::InvalidTransition(
                    phase.stage(),
                ));
            }
        };
        let plan = plan.clone();
        *self = Self::Terminal {
            plan,
            outcome: CalibratedRecordingOutcome::Completed { mask },
        };
        Ok(())
    }

    pub fn complete_recording_start(&mut self) -> Result<(), CalibratedRecordingTransitionError> {
        let Self::Active { plan, phase } = self else {
            return Err(CalibratedRecordingTransitionError::NotActive);
        };
        let CalibratedRecordingPhase::RecordingStart { mask } = phase else {
            return Err(CalibratedRecordingTransitionError::InvalidTransition(
                phase.stage(),
            ));
        };
        let mask = mask.clone();
        let plan = plan.clone();
        *self = Self::Terminal {
            plan,
            outcome: CalibratedRecordingOutcome::Completed { mask },
        };
        Ok(())
    }

    pub fn fail(
        &mut self,
        failure: CalibratedRecordingFailure,
    ) -> Result<(), CalibratedRecordingTransitionError> {
        self.terminate(CalibratedRecordingOutcome::Failed(failure))
    }

    pub fn cancel(
        &mut self,
        cancellation: CalibratedRecordingCancellation,
    ) -> Result<(), CalibratedRecordingTransitionError> {
        self.terminate(CalibratedRecordingOutcome::Cancelled(cancellation))
    }

    fn terminate(
        &mut self,
        outcome: CalibratedRecordingOutcome,
    ) -> Result<(), CalibratedRecordingTransitionError> {
        let Self::Active { plan, .. } = self else {
            return Err(CalibratedRecordingTransitionError::NotActive);
        };
        *self = Self::Terminal {
            plan: plan.clone(),
            outcome,
        };
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CalibratedRecordingAdvance {
    Inactive,
    Waiting,
    Transitioned(CalibratedRecordingStage),
    Completed,
    Failed(CalibratedRecordingFailure),
    Cancelled(CalibratedRecordingCancellation),
}

pub enum CalibratedRecordingDecision {
    Wait,
    StartBaseline,
    StopBaseline {
        generation: u64,
    },
    ApplyMask {
        configuration: Box<ConfigurationState>,
        application: Box<HotPixelMaskApplication>,
        mask: CalibratedRecordingMask,
    },
    ReopenCamera {
        configuration: Box<ConfigurationState>,
    },
    StartVerification,
    StartRecording,
    CompleteCalibration,
    Fail(CalibratedRecordingFailure),
}

pub fn calibrated_failure(
    stage: CalibratedRecordingFailureStage,
    reason: CalibratedRecordingFailureReason,
    detail: impl Into<String>,
) -> CalibratedRecordingDecision {
    CalibratedRecordingDecision::Fail(CalibratedRecordingFailure {
        stage,
        reason,
        detail: detail.into(),
    })
}

pub fn calibrated_deadline_due(started_at: Instant, window: Duration, now: Instant) -> bool {
    now.saturating_duration_since(started_at) >= window
}

pub fn calibrated_recording_decision(
    state: &CalibratedRecordingState,
    snapshot: &Snapshot,
    now: Instant,
) -> CalibratedRecordingDecision {
    let CalibratedRecordingState::Active { plan, phase } = state else {
        return CalibratedRecordingDecision::Wait;
    };
    let Some(stage) = CalibratedRecordingFailureStage::from_stage(state.stage()) else {
        return CalibratedRecordingDecision::Wait;
    };
    if !source_ready_for_hot_pixel(snapshot) {
        return calibrated_failure(
            stage,
            CalibratedRecordingFailureReason::SourceNotReady,
            "Calibrate and Record requires a ready, running camera",
        );
    }
    match phase {
        CalibratedRecordingPhase::BaselineRequested => CalibratedRecordingDecision::StartBaseline,
        CalibratedRecordingPhase::BaselineMeasuring {
            generation,
            started_at,
        } => {
            calibrated_baseline_decision(plan, *generation, Some(*started_at), false, snapshot, now)
        }
        CalibratedRecordingPhase::BaselineStopping { generation } => {
            calibrated_baseline_decision(plan, *generation, None, true, snapshot, now)
        }
        CalibratedRecordingPhase::ApplySubmitted { request, mask } => {
            calibrated_apply_decision(plan, *request, mask, snapshot)
        }
        CalibratedRecordingPhase::ReopenSubmitted { request, mask } => {
            calibrated_reopen_decision(plan, *request, mask, snapshot)
        }
        CalibratedRecordingPhase::VerificationMeasuring {
            generation,
            started_at,
            mask,
        } => calibrated_verification_decision(
            plan,
            *generation,
            Some(*started_at),
            false,
            mask,
            snapshot,
            now,
        ),
        CalibratedRecordingPhase::VerificationStopping { generation, mask } => {
            calibrated_verification_decision(plan, *generation, None, true, mask, snapshot, now)
        }
        CalibratedRecordingPhase::RecordingStart { mask } => {
            calibrated_recording_start_decision(plan, mask, snapshot)
        }
    }
}

pub fn calibrated_baseline_decision(
    plan: &CalibratedRecordingPlan,
    generation: u64,
    started_at: Option<Instant>,
    stop_sent: bool,
    snapshot: &Snapshot,
    now: Instant,
) -> CalibratedRecordingDecision {
    if let Some(cancellation) = snapshot
        .hot_pixel
        .cancellation()
        .filter(|cancellation| cancellation.generation == generation)
    {
        return calibrated_failure(
            CalibratedRecordingFailureStage::Baseline,
            CalibratedRecordingFailureReason::BaselineCancelled(cancellation.reason),
            format!("baseline generation {generation} was cancelled"),
        );
    }
    let window = plan.profile.detection.baseline_window;
    if let Some(report) = snapshot
        .hot_pixel
        .latest_report
        .as_ref()
        .filter(|report| report.generation == generation)
    {
        match report.status {
            capture_protocol::wire::HotPixelBaselineStatus::Completed => {
                if snapshot.hot_pixel.awaiting_generation() == Some(generation) {
                    return CalibratedRecordingDecision::Wait;
                }
                let mask = match calibrated_recording_mask(plan, report) {
                    Ok(mask) => mask,
                    Err((reason, detail)) => {
                        return calibrated_failure(
                            CalibratedRecordingFailureStage::MaskSelection,
                            reason,
                            detail,
                        );
                    }
                };
                let configuration = match calibrated_recording_configuration(plan, snapshot, &mask)
                {
                    Ok(configuration) => configuration,
                    Err((reason, detail)) => {
                        return calibrated_failure(
                            CalibratedRecordingFailureStage::Apply,
                            reason,
                            detail,
                        );
                    }
                };
                let application = HotPixelMaskApplication {
                    pre_mask_report: report.clone(),
                    selected_slots: mask.selected_slots.clone(),
                    applied_mask_words: mask.words.clone(),
                };
                return CalibratedRecordingDecision::ApplyMask {
                    configuration: Box::new(configuration),
                    application: Box::new(application),
                    mask,
                };
            }
            capture_protocol::wire::HotPixelBaselineStatus::Idle
            | capture_protocol::wire::HotPixelBaselineStatus::Running => {
                if started_at
                    .is_some_and(|started_at| calibrated_deadline_due(started_at, window, now))
                    && !stop_sent
                    && !snapshot.hot_pixel.stop_requested()
                {
                    return CalibratedRecordingDecision::StopBaseline { generation };
                }
                return CalibratedRecordingDecision::Wait;
            }
            status => {
                return calibrated_failure(
                    CalibratedRecordingFailureStage::Baseline,
                    CalibratedRecordingFailureReason::BaselineReportStatus(status),
                    format!(
                        "baseline generation {generation} reported {}",
                        hot_pixel_baseline_status_copy(status)
                    ),
                );
            }
        }
    }
    if snapshot.hot_pixel.awaiting_generation() == Some(generation) {
        if started_at.is_some_and(|started_at| calibrated_deadline_due(started_at, window, now))
            && !stop_sent
            && !snapshot.hot_pixel.stop_requested()
        {
            return CalibratedRecordingDecision::StopBaseline { generation };
        }
        return CalibratedRecordingDecision::Wait;
    }
    if let Some(latest) = snapshot.hot_pixel.latest_report.as_ref() {
        return calibrated_failure(
            CalibratedRecordingFailureStage::Baseline,
            CalibratedRecordingFailureReason::BaselineReportStale {
                report_generation: latest.generation,
                requested_generation: generation,
            },
            format!("baseline generation {generation} has no matching report"),
        );
    }
    if let Some(error) = snapshot.hot_pixel.failure_message() {
        return calibrated_failure(
            CalibratedRecordingFailureStage::Baseline,
            CalibratedRecordingFailureReason::BaselineCommandFailed,
            error.to_owned(),
        );
    }
    calibrated_failure(
        CalibratedRecordingFailureStage::Baseline,
        CalibratedRecordingFailureReason::BaselineReportMissing,
        format!("baseline generation {generation} finished without a report"),
    )
}

pub fn calibrated_apply_decision(
    _plan: &CalibratedRecordingPlan,
    request: CalibratedRequest,
    mask: &CalibratedRecordingMask,
    snapshot: &Snapshot,
) -> CalibratedRecordingDecision {
    let CalibratedRequest {
        session_generation,
        request_id,
    } = request;
    if let Some(pending) = snapshot.pending_configuration_request {
        if !request.matches_pending(pending) {
            return calibrated_failure(
                CalibratedRecordingFailureStage::Apply,
                CalibratedRecordingFailureReason::ConfigurationSuperseded,
                format!(
                    "pending request {}.{} replaced the mask apply {session_generation}.{request_id}",
                    pending.0, pending.1
                ),
            );
        }
        if snapshot.configuration_state.as_ref().is_some_and(|state| {
            matches!(
                state.apply_status,
                capture_protocol::wire::ApplyStatus::Rejected
                    | capture_protocol::wire::ApplyStatus::Failed
            )
        }) {
            return calibrated_failure(
                CalibratedRecordingFailureStage::Apply,
                CalibratedRecordingFailureReason::ConfigurationRejected,
                snapshot
                    .configuration_error
                    .clone()
                    .unwrap_or_else(|| "the camera rejected the mask apply".into()),
            );
        }
        return CalibratedRecordingDecision::Wait;
    }
    let Some(state) = snapshot.configuration_state.as_ref() else {
        return calibrated_failure(
            CalibratedRecordingFailureStage::Apply,
            CalibratedRecordingFailureReason::ConfigurationUnavailable,
            "the camera configuration disappeared during the mask apply",
        );
    };
    if state.session_generation != session_generation {
        return calibrated_failure(
            CalibratedRecordingFailureStage::Apply,
            CalibratedRecordingFailureReason::SessionGenerationChanged {
                expected: session_generation,
                observed: state.session_generation,
            },
            "the camera session changed during the mask apply",
        );
    }
    let Some(record) = snapshot.hot_pixel_calibration.record() else {
        return calibrated_failure(
            CalibratedRecordingFailureStage::Apply,
            CalibratedRecordingFailureReason::CalibrationRecordMissing,
            "the mask apply did not create a session calibration record",
        );
    };
    if record.configuration_request_id != request_id
        || record.applied_session_generation != session_generation
    {
        return calibrated_failure(
            CalibratedRecordingFailureStage::Apply,
            CalibratedRecordingFailureReason::CalibrationRecordMissing,
            "the calibration record does not describe the mask-apply request",
        );
    }
    match snapshot.hot_pixel_calibration.status() {
        HotPixelCalibrationStatus::Invalidated(reason) => {
            return calibrated_failure(
                CalibratedRecordingFailureStage::Apply,
                CalibratedRecordingFailureReason::CalibrationInvalidated(reason),
                "the calibration was invalidated before the apply acknowledgement",
            );
        }
        HotPixelCalibrationStatus::Unavailable(reason) => {
            return calibrated_failure(
                CalibratedRecordingFailureStage::Apply,
                CalibratedRecordingFailureReason::CalibrationUnavailable,
                format!(
                    "the calibration is unavailable because {}",
                    HotPixelCalibrationStatus::Unavailable(reason).copy()
                ),
            );
        }
        HotPixelCalibrationStatus::AwaitingVerification | HotPixelCalibrationStatus::Current => {}
    }
    if matches!(
        state.apply_status,
        capture_protocol::wire::ApplyStatus::Rejected | capture_protocol::wire::ApplyStatus::Failed
    ) {
        return calibrated_failure(
            CalibratedRecordingFailureStage::Apply,
            CalibratedRecordingFailureReason::ConfigurationRejected,
            state
                .error
                .clone()
                .unwrap_or_else(|| "the camera rejected the mask apply".into()),
        );
    }
    if state.request_id == request_id
        && state.apply_status == capture_protocol::wire::ApplyStatus::DriverCallReturned
        && state.requested.pixel_mask == mask.words
    {
        return CalibratedRecordingDecision::ReopenCamera {
            configuration: Box::new(state.clone()),
        };
    }
    let acknowledged = snapshot
        .acknowledged_configuration
        .as_ref()
        .filter(|configuration| configuration.pixel_mask == mask.words)
        .filter(|_| {
            state.acknowledged_request_id == request_id
                && matches!(
                    state.apply_status,
                    capture_protocol::wire::ApplyStatus::AppliedUnverified
                        | capture_protocol::wire::ApplyStatus::VerifiedReadback
                )
        });
    let Some(acknowledged) = acknowledged else {
        return calibrated_failure(
            CalibratedRecordingFailureStage::Apply,
            CalibratedRecordingFailureReason::ConfigurationNotAcknowledged,
            "the camera did not acknowledge the exact mask-apply request",
        );
    };
    let mut configuration = state.clone();
    configuration.requested = acknowledged.clone();
    CalibratedRecordingDecision::ReopenCamera {
        configuration: Box::new(configuration),
    }
}

pub fn calibrated_reopen_decision(
    plan: &CalibratedRecordingPlan,
    request: CalibratedRequest,
    _mask: &CalibratedRecordingMask,
    snapshot: &Snapshot,
) -> CalibratedRecordingDecision {
    let CalibratedRequest {
        session_generation,
        request_id,
    } = request;
    if snapshot.hot_pixel_calibration.status()
        == HotPixelCalibrationStatus::Invalidated(
            HotPixelCalibrationInvalidationReason::ConfigurationRejected,
        )
    {
        return calibrated_failure(
            CalibratedRecordingFailureStage::Reopen,
            CalibratedRecordingFailureReason::ReopenRejected,
            snapshot
                .configuration_error
                .clone()
                .unwrap_or_else(|| "the camera rejected the reopen".into()),
        );
    }
    if snapshot.hot_pixel_calibration.status()
        == HotPixelCalibrationStatus::Invalidated(
            HotPixelCalibrationInvalidationReason::SessionGenerationChanged,
        )
    {
        let observed = snapshot
            .configuration_state
            .as_ref()
            .map_or(0, |state| state.session_generation);
        return calibrated_failure(
            CalibratedRecordingFailureStage::Reopen,
            CalibratedRecordingFailureReason::SessionGenerationChanged {
                expected: session_generation,
                observed,
            },
            "the camera session changed before the reopen was acknowledged",
        );
    }
    if let Some(pending) = snapshot.pending_configuration_request {
        if !request.matches_pending(pending) {
            return calibrated_failure(
                CalibratedRecordingFailureStage::Reopen,
                CalibratedRecordingFailureReason::ConfigurationSuperseded,
                format!(
                    "pending request {}.{} replaced the reopen request {session_generation}.{request_id}",
                    pending.0, pending.1
                ),
            );
        }
        if snapshot.configuration_state.as_ref().is_some_and(|state| {
            matches!(
                state.apply_status,
                capture_protocol::wire::ApplyStatus::Rejected
                    | capture_protocol::wire::ApplyStatus::Failed
            )
        }) {
            return calibrated_failure(
                CalibratedRecordingFailureStage::Reopen,
                CalibratedRecordingFailureReason::ReopenRejected,
                snapshot
                    .configuration_error
                    .clone()
                    .unwrap_or_else(|| "the camera rejected the reopen".into()),
            );
        }
        return CalibratedRecordingDecision::Wait;
    }
    let Some(record) = snapshot.hot_pixel_calibration.record() else {
        return calibrated_failure(
            CalibratedRecordingFailureStage::Reopen,
            CalibratedRecordingFailureReason::CalibrationRecordMissing,
            "the session calibration record disappeared during the reopen",
        );
    };
    let Some(state) = snapshot.configuration_state.as_ref() else {
        return calibrated_failure(
            CalibratedRecordingFailureStage::Reopen,
            CalibratedRecordingFailureReason::ConfigurationUnavailable,
            "the camera configuration disappeared during the reopen",
        );
    };
    if matches!(
        state.apply_status,
        capture_protocol::wire::ApplyStatus::Rejected | capture_protocol::wire::ApplyStatus::Failed
    ) {
        return calibrated_failure(
            CalibratedRecordingFailureStage::Reopen,
            CalibratedRecordingFailureReason::ReopenRejected,
            state
                .error
                .clone()
                .unwrap_or_else(|| "the camera rejected the reopen".into()),
        );
    }
    let Some(reopened) = record.reopened_session_generation else {
        if state.session_generation != session_generation {
            return calibrated_failure(
                CalibratedRecordingFailureStage::Reopen,
                CalibratedRecordingFailureReason::SessionGenerationChanged {
                    expected: session_generation,
                    observed: state.session_generation,
                },
                "the camera session changed without recording the reopen",
            );
        }
        return calibrated_failure(
            CalibratedRecordingFailureStage::Reopen,
            CalibratedRecordingFailureReason::ReopenNotAcknowledged,
            "the reopen request finished without a fresh camera session",
        );
    };
    if reopened <= record.applied_session_generation {
        return calibrated_failure(
            CalibratedRecordingFailureStage::Reopen,
            CalibratedRecordingFailureReason::FreshSessionMissing,
            format!(
                "reopened session {reopened} did not advance past applied session {}",
                record.applied_session_generation
            ),
        );
    }
    if state.session_generation != reopened {
        return calibrated_failure(
            CalibratedRecordingFailureStage::Reopen,
            CalibratedRecordingFailureReason::SessionGenerationChanged {
                expected: reopened,
                observed: state.session_generation,
            },
            "the active camera session does not match the acknowledged reopen",
        );
    }
    if !plan.verify_post_mask {
        return calibrated_failure(
            CalibratedRecordingFailureStage::Verification,
            CalibratedRecordingFailureReason::VerificationNotRequested,
            "the flow was configured without post-mask verification",
        );
    }
    if snapshot.hot_pixel_calibration.status() != HotPixelCalibrationStatus::AwaitingVerification {
        return calibrated_failure(
            CalibratedRecordingFailureStage::Verification,
            CalibratedRecordingFailureReason::CalibrationNotCurrent,
            format!(
                "the reopened calibration is {}, not awaiting verification",
                snapshot.hot_pixel_calibration.status().copy()
            ),
        );
    }
    CalibratedRecordingDecision::StartVerification
}

pub fn calibrated_verification_decision(
    plan: &CalibratedRecordingPlan,
    generation: u64,
    started_at: Option<Instant>,
    stop_sent: bool,
    mask: &CalibratedRecordingMask,
    snapshot: &Snapshot,
    now: Instant,
) -> CalibratedRecordingDecision {
    if let Some(cancellation) = snapshot
        .hot_pixel
        .cancellation()
        .filter(|cancellation| cancellation.generation == generation)
    {
        return calibrated_failure(
            CalibratedRecordingFailureStage::Verification,
            CalibratedRecordingFailureReason::VerificationCancelled(cancellation.reason),
            format!("verification generation {generation} was cancelled"),
        );
    }
    if let HotPixelCalibrationStatus::Invalidated(reason) = snapshot.hot_pixel_calibration.status()
    {
        return calibrated_failure(
            CalibratedRecordingFailureStage::Verification,
            CalibratedRecordingFailureReason::CalibrationInvalidated(reason),
            "the calibration was invalidated during post-mask verification",
        );
    }
    let window = plan.profile.detection.baseline_window;
    if let Some(report) = snapshot
        .hot_pixel
        .latest_report
        .as_ref()
        .filter(|report| report.generation == generation)
    {
        match report.status {
            capture_protocol::wire::HotPixelBaselineStatus::Completed => {
                if snapshot.hot_pixel.awaiting_generation() == Some(generation) {
                    return CalibratedRecordingDecision::Wait;
                }
                let Some(record) = snapshot.hot_pixel_calibration.record() else {
                    return calibrated_failure(
                        CalibratedRecordingFailureStage::Verification,
                        CalibratedRecordingFailureReason::CalibrationRecordMissing,
                        "the post-mask report has no session calibration record",
                    );
                };
                let current_report_matches = snapshot
                    .hot_pixel_calibration
                    .current_post_mask_report()
                    .is_some_and(|current| current.generation == generation);
                let session_matches = snapshot.configuration_state.as_ref().is_some_and(|state| {
                    state.session_generation == record.reopened_session_generation.unwrap_or(0)
                });
                let mask_matches = record.pre_mask_generation == mask.baseline_generation
                    && snapshot
                        .acknowledged_configuration
                        .as_ref()
                        .is_some_and(|configuration| configuration.pixel_mask == mask.words)
                    && record.applied_mask_words == mask.words;
                if snapshot.hot_pixel_calibration.is_current()
                    && current_report_matches
                    && session_matches
                    && mask_matches
                {
                    return if plan.start_recording {
                        CalibratedRecordingDecision::StartRecording
                    } else {
                        CalibratedRecordingDecision::CompleteCalibration
                    };
                }
                return calibrated_failure(
                    CalibratedRecordingFailureStage::Verification,
                    CalibratedRecordingFailureReason::VerificationNotCurrent,
                    format!(
                        "completed verification generation {generation} did not become current for the active session and applied mask"
                    ),
                );
            }
            capture_protocol::wire::HotPixelBaselineStatus::Idle
            | capture_protocol::wire::HotPixelBaselineStatus::Running => {
                if started_at
                    .is_some_and(|started_at| calibrated_deadline_due(started_at, window, now))
                    && !stop_sent
                    && !snapshot.hot_pixel.stop_requested()
                {
                    return CalibratedRecordingDecision::StopBaseline { generation };
                }
                return CalibratedRecordingDecision::Wait;
            }
            status => {
                return calibrated_failure(
                    CalibratedRecordingFailureStage::Verification,
                    CalibratedRecordingFailureReason::VerificationReportStatus(status),
                    format!(
                        "verification generation {generation} reported {}",
                        hot_pixel_baseline_status_copy(status)
                    ),
                );
            }
        }
    }
    if snapshot.hot_pixel.awaiting_generation() == Some(generation) {
        if started_at.is_some_and(|started_at| calibrated_deadline_due(started_at, window, now))
            && !stop_sent
            && !snapshot.hot_pixel.stop_requested()
        {
            return CalibratedRecordingDecision::StopBaseline { generation };
        }
        return CalibratedRecordingDecision::Wait;
    }
    if let Some(latest) = snapshot.hot_pixel.latest_report.as_ref() {
        return calibrated_failure(
            CalibratedRecordingFailureStage::Verification,
            CalibratedRecordingFailureReason::VerificationReportStale {
                report_generation: latest.generation,
                requested_generation: generation,
            },
            format!("verification generation {generation} has no matching report"),
        );
    }
    if let Some(error) = snapshot.hot_pixel.failure_message() {
        return calibrated_failure(
            CalibratedRecordingFailureStage::Verification,
            CalibratedRecordingFailureReason::VerificationCommandFailed,
            error.to_owned(),
        );
    }
    calibrated_failure(
        CalibratedRecordingFailureStage::Verification,
        CalibratedRecordingFailureReason::VerificationReportMissing,
        format!("verification generation {generation} finished without a report"),
    )
}

pub fn calibrated_recording_start_decision(
    plan: &CalibratedRecordingPlan,
    mask: &CalibratedRecordingMask,
    snapshot: &Snapshot,
) -> CalibratedRecordingDecision {
    let Some(record) = snapshot.hot_pixel_calibration.record() else {
        return calibrated_failure(
            CalibratedRecordingFailureStage::RecordingStart,
            CalibratedRecordingFailureReason::CalibrationNotCurrent,
            "recording requires a session calibration record",
        );
    };
    if !snapshot.hot_pixel_calibration.is_current() {
        return calibrated_failure(
            CalibratedRecordingFailureStage::RecordingStart,
            CalibratedRecordingFailureReason::CalibrationNotCurrent,
            format!(
                "recording requires a current calibration, but the calibration is {}",
                snapshot.hot_pixel_calibration.status().copy()
            ),
        );
    }
    let reopened = record.reopened_session_generation;
    let active_session = snapshot
        .configuration_state
        .as_ref()
        .map(|state| state.session_generation);
    if reopened.is_none() || reopened != active_session {
        return calibrated_failure(
            CalibratedRecordingFailureStage::RecordingStart,
            CalibratedRecordingFailureReason::SessionGenerationChanged {
                expected: reopened.unwrap_or(0),
                observed: active_session.unwrap_or(0),
            },
            "recording requires the calibration's reopened camera session",
        );
    }
    if record.applied_mask_words != mask.words
        || active_hot_pixel_mask(snapshot) != Some(mask.words.as_slice())
    {
        return calibrated_failure(
            CalibratedRecordingFailureStage::RecordingStart,
            CalibratedRecordingFailureReason::AppliedMaskMismatch,
            "recording requires the active camera mask to match the calibration mask",
        );
    }
    if !plan.start_recording {
        return CalibratedRecordingDecision::CompleteCalibration;
    }
    if snapshot.recording_context != plan.recording_context {
        return calibrated_failure(
            CalibratedRecordingFailureStage::RecordingStart,
            CalibratedRecordingFailureReason::RecordingContextChanged,
            "the recording context changed while calibration was running",
        );
    }
    if snapshot.pending_configuration_request.is_some() || snapshot.pending_camera_reopen {
        return calibrated_failure(
            CalibratedRecordingFailureStage::RecordingStart,
            CalibratedRecordingFailureReason::RecordingRejected,
            "a camera configuration request is still pending",
        );
    }
    if recording_locked(snapshot) {
        return calibrated_failure(
            CalibratedRecordingFailureStage::RecordingStart,
            CalibratedRecordingFailureReason::RecordingLocked,
            "recording is not confirmed idle",
        );
    }
    let recorded_path = snapshot
        .diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.recording.path.as_deref());
    if recording_destination_matches(recorded_path, Some(plan.destination.as_str())) {
        return calibrated_failure(
            CalibratedRecordingFailureStage::RecordingStart,
            CalibratedRecordingFailureReason::RecordingDestinationUsed,
            plan.destination.clone(),
        );
    }
    CalibratedRecordingDecision::StartRecording
}

pub fn calibrated_recording_mask(
    plan: &CalibratedRecordingPlan,
    report: &HotPixelBaselineReport,
) -> Result<CalibratedRecordingMask, (CalibratedRecordingFailureReason, String)> {
    let profile = hot_pixel_active_profile(report.profile)
        .map_err(|error| (CalibratedRecordingFailureReason::ProfileUnavailable, error))?;
    if plan.profile.mask != profile.mask {
        return Err((
            CalibratedRecordingFailureReason::ProfileUnavailable,
            "the baseline mask profile does not match the active camera profile".into(),
        ));
    }
    if profile.mask.sensor_width != report.sensor_width
        || profile.mask.sensor_height != report.sensor_height
    {
        return Err((
            CalibratedRecordingFailureReason::ProfileUnavailable,
            format!(
                "baseline geometry {}x{} does not match the {}x{} mask profile",
                report.sensor_width,
                report.sensor_height,
                profile.mask.sensor_width,
                profile.mask.sensor_height
            ),
        ));
    }
    let candidates: Vec<&HotPixelCandidateReport> = match &plan.selection {
        HotPixelMaskSelection::Dominant => match report.candidates.first() {
            Some(candidate) => vec![candidate],
            None => {
                return Err((
                    CalibratedRecordingFailureReason::NoCandidates,
                    "the completed baseline ranked no candidate pixels".into(),
                ));
            }
        },
        HotPixelMaskSelection::Detected => {
            if report.candidates.is_empty() {
                return Err((
                    CalibratedRecordingFailureReason::NoCandidates,
                    "the completed baseline ranked no candidate pixels".into(),
                ));
            }
            report.candidates.iter().collect()
        }
        HotPixelMaskSelection::Selected(selection) => {
            if selection.is_empty() {
                return Err((
                    CalibratedRecordingFailureReason::NoSelectedPixels,
                    "the flow was admitted with an empty explicit selection".into(),
                ));
            }
            let selected = report
                .candidates
                .iter()
                .filter(|candidate| selection.contains(&(candidate.x, candidate.y)))
                .collect::<Vec<_>>();
            if selected.len() != selection.len() {
                let missing = selection
                    .iter()
                    .filter(|coordinate| {
                        !report
                            .candidates
                            .iter()
                            .any(|candidate| (candidate.x, candidate.y) == **coordinate)
                    })
                    .map(|(x, y)| format!("({x}, {y})"))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err((
                    CalibratedRecordingFailureReason::SelectedPixelAbsent,
                    format!("selected pixel(s) absent from the baseline: {missing}"),
                ));
            }
            selected
        }
    };
    if candidates.len() > profile.mask.maximum_entries {
        return Err((
            CalibratedRecordingFailureReason::SelectionExceedsMask,
            format!(
                "{} selected candidate(s) exceed the {}-entry mask",
                candidates.len(),
                profile.mask.maximum_entries
            ),
        ));
    }
    let mut words = vec![0_u64; profile.mask.word_count];
    let mut selected_slots = Vec::with_capacity(candidates.len());
    for (slot, candidate) in candidates.iter().enumerate() {
        profile
            .mask
            .place_pixel(&mut words, slot, candidate.x, candidate.y)
            .map_err(|error| {
                (
                    CalibratedRecordingFailureReason::MaskProfile(error),
                    format!(
                        "candidate ({}, {}) could not be packed into mask slot {slot}",
                        candidate.x, candidate.y
                    ),
                )
            })?;
        selected_slots.push(HotPixelCalibrationSlot {
            slot,
            x: candidate.x,
            y: candidate.y,
        });
    }
    if words.len() != profile.mask.word_count {
        return Err((
            CalibratedRecordingFailureReason::MaskWordCount {
                expected: profile.mask.word_count,
                actual: words.len(),
            },
            "the packed mask word count does not match the active profile".into(),
        ));
    }
    Ok(CalibratedRecordingMask {
        baseline_generation: report.generation,
        selected_slots,
        words,
        profile,
    })
}

pub fn calibrated_recording_configuration(
    plan: &CalibratedRecordingPlan,
    snapshot: &Snapshot,
    mask: &CalibratedRecordingMask,
) -> Result<ConfigurationState, (CalibratedRecordingFailureReason, String)> {
    let Some(state) = snapshot.configuration_state.clone() else {
        return Err((
            CalibratedRecordingFailureReason::ConfigurationUnavailable,
            "the camera configuration is unavailable".into(),
        ));
    };
    if state.session_generation != plan.session_generation {
        return Err((
            CalibratedRecordingFailureReason::SessionGenerationChanged {
                expected: plan.session_generation,
                observed: state.session_generation,
            },
            "the camera session changed before the mask apply".into(),
        ));
    }
    let mut requested = state.requested.clone();
    requested.pixel_mask.clone_from(&mask.words);
    configuration::validate_sensor_configuration(&requested, None).map_err(|error| {
        (
            CalibratedRecordingFailureReason::ConfigurationInvalid,
            error.to_string(),
        )
    })?;
    let mut state = state;
    state.requested = requested;
    Ok(state)
}

impl Supervisor {
    pub fn calibrated_recording(&self) -> CalibratedRecordingState {
        self.calibrated_recording
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .state()
            .clone()
    }

    pub fn start_calibrated_recording(
        &self,
        destination: String,
        accumulation_ms: u32,
        selection: HotPixelMaskSelection,
        verify_post_mask: bool,
        start_recording: bool,
    ) -> Result<(), String> {
        if self.is_recording_preparation_active() {
            return Err(
                "Recording preparation is active. Let it start the recording or cancel it first."
                    .into(),
            );
        }
        self.start_calibrated_recording_inner(
            destination,
            accumulation_ms,
            selection,
            verify_post_mask,
            start_recording,
        )
    }

    pub(super) fn start_calibrated_recording_inner(
        &self,
        destination: String,
        accumulation_ms: u32,
        selection: HotPixelMaskSelection,
        verify_post_mask: bool,
        start_recording: bool,
    ) -> Result<(), String> {
        if destination.is_empty()
            || destination.len() > 4096
            || destination.chars().any(char::is_control)
        {
            return Err(
                "recording destination requires nonempty text of at most 4096 bytes without control characters"
                    .into(),
            );
        }
        if accumulation_ms > 10_000 {
            return Err("recording accumulation exceeds 10000 ms".into());
        }
        {
            let mut slot = self
                .calibrated_recording
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let calibrated = slot.state_mut();
            if calibrated.is_active() {
                return Err("Calibrate and Record is already active".into());
            }
            let snapshot = self.snapshot();
            if snapshot.source != Some(capture_protocol::Source::Camera)
                || snapshot.phase != Phase::Running
                || !snapshot.camera_ready
            {
                return Err("Calibrate and Record requires a ready, running camera preview".into());
            }
            if recording_locked(&snapshot) {
                return Err(
                    "Calibrate and Record requires recording stopped and confirmed idle".into(),
                );
            }
            if snapshot.pending_configuration_request.is_some() || snapshot.pending_camera_reopen {
                return Err(
                    "wait for the pending camera configuration request before calibrating".into(),
                );
            }
            if snapshot.hot_pixel.is_running() {
                return Err(
                    "stop the active hot-pixel baseline before starting Calibrate and Record"
                        .into(),
                );
            }
            let capabilities = snapshot
                .device_capabilities
                .as_ref()
                .ok_or_else(|| "camera capabilities are unavailable for calibration".to_owned())?;
            let profile =
                hot_pixel_active_profile(capabilities.hot_pixel_profile).map_err(|error| {
                    format!("Calibrate and Record requires an active mask profile: {error}")
                })?;
            let session_generation = snapshot
                .configuration_state
                .as_ref()
                .map(|state| state.session_generation)
                .filter(|generation| *generation > 0)
                .ok_or_else(|| "the active camera session is unavailable".to_owned())?;
            snapshot.recording_context.validate()?;
            let recorded_path = snapshot
                .diagnostics
                .as_ref()
                .and_then(|diagnostics| diagnostics.recording.path.as_deref());
            if recording_destination_matches(recorded_path, Some(destination.as_str())) {
                return Err(
                    "choose a new recording destination; this path was already used".into(),
                );
            }
            *calibrated = CalibratedRecordingState::preserve(CalibratedRecordingPlan {
                destination,
                accumulation_ms,
                recording_context: snapshot.recording_context.clone(),
                selection,
                verify_post_mask,
                start_recording,
                session_generation,
                profile,
            });
        }
        self.notifications.notify();
        match self.advance_calibrated_recording() {
            CalibratedRecordingAdvance::Failed(failure) => Err(failure.to_string()),
            _ => Ok(()),
        }
    }

    pub fn advance_calibrated_recording(&self) -> CalibratedRecordingAdvance {
        {
            let mut slot = self
                .calibrated_recording
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !slot.begin_advance() {
                return CalibratedRecordingAdvance::Waiting;
            }
        }
        let _guard = AdvanceGuard(self.calibrated_recording.as_ref());
        let state = self.calibrated_recording();
        match &state {
            CalibratedRecordingState::Terminal {
                outcome: CalibratedRecordingOutcome::Completed { .. },
                ..
            } => return CalibratedRecordingAdvance::Completed,
            CalibratedRecordingState::Terminal {
                outcome: CalibratedRecordingOutcome::Cancelled(cancellation),
                ..
            } => return CalibratedRecordingAdvance::Cancelled(cancellation.clone()),
            CalibratedRecordingState::Terminal {
                outcome: CalibratedRecordingOutcome::Failed(failure),
                ..
            } => return CalibratedRecordingAdvance::Failed(failure.clone()),
            CalibratedRecordingState::Idle => return CalibratedRecordingAdvance::Inactive,
            CalibratedRecordingState::Active { .. } => {}
        }
        let Some(plan) = state.plan().cloned() else {
            return CalibratedRecordingAdvance::Inactive;
        };
        let snapshot = self.snapshot();
        let decision = calibrated_recording_decision(&state, &snapshot, Instant::now());
        match decision {
            CalibratedRecordingDecision::Wait => CalibratedRecordingAdvance::Waiting,
            CalibratedRecordingDecision::Fail(failure) => {
                self.fail_calibrated_recording(failure.clone());
                CalibratedRecordingAdvance::Failed(failure)
            }
            CalibratedRecordingDecision::StartBaseline => match self.start_hot_pixel_baseline() {
                Ok(generation) => {
                    let transition = self.update_calibrated_recording(|state| {
                        state.begin_baseline(generation, Instant::now())
                    });
                    if transition.is_err() {
                        if let Err(error) = self.stop_hot_pixel_baseline() {
                            eprintln!(
                                "calibrated recording baseline rollback stop failed: {error}"
                            );
                        }
                        return CalibratedRecordingAdvance::Waiting;
                    }
                    CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Baseline)
                }
                Err(error) => {
                    let failure = CalibratedRecordingFailure {
                        stage: CalibratedRecordingFailureStage::Baseline,
                        reason: CalibratedRecordingFailureReason::BaselineCommandFailed,
                        detail: error,
                    };
                    self.fail_calibrated_recording(failure.clone());
                    CalibratedRecordingAdvance::Failed(failure)
                }
            },
            CalibratedRecordingDecision::StopBaseline { generation } => {
                let transition =
                    self.update_calibrated_recording(|state| state.request_stop(generation));
                if transition.is_err() {
                    return CalibratedRecordingAdvance::Waiting;
                }
                match self.stop_hot_pixel_baseline() {
                    Ok(_) => CalibratedRecordingAdvance::Waiting,
                    Err(error)
                        if error.contains("already finishing")
                            || error.contains("no hot-pixel baseline is awaiting a report") =>
                    {
                        CalibratedRecordingAdvance::Waiting
                    }
                    Err(error) => {
                        let failure = CalibratedRecordingFailure {
                            stage: CalibratedRecordingFailureStage::from_stage(state.stage())
                                .unwrap_or(CalibratedRecordingFailureStage::Baseline),
                            reason: CalibratedRecordingFailureReason::BaselineCommandFailed,
                            detail: format!(
                                "baseline generation {generation} stop failed: {error}"
                            ),
                        };
                        self.fail_calibrated_recording(failure.clone());
                        CalibratedRecordingAdvance::Failed(failure)
                    }
                }
            }
            CalibratedRecordingDecision::ApplyMask {
                configuration,
                application,
                mask,
            } => {
                let session_generation = plan.session_generation;
                match self.submit_hot_pixel_mask_application(*configuration, *application) {
                    Ok(request_id) => {
                        if self
                            .update_calibrated_recording(|state| {
                                state.submit_mask_apply(
                                    CalibratedRequest::new(session_generation, request_id),
                                    mask,
                                )
                            })
                            .is_err()
                        {
                            return CalibratedRecordingAdvance::Waiting;
                        }
                        CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Apply)
                    }
                    Err(error) => {
                        let failure = CalibratedRecordingFailure {
                            stage: CalibratedRecordingFailureStage::Apply,
                            reason: CalibratedRecordingFailureReason::ConfigurationRejected,
                            detail: error,
                        };
                        self.fail_calibrated_recording(failure.clone());
                        CalibratedRecordingAdvance::Failed(failure)
                    }
                }
            }
            CalibratedRecordingDecision::ReopenCamera { configuration } => {
                if state.mask().is_none() {
                    let failure = CalibratedRecordingFailure {
                        stage: CalibratedRecordingFailureStage::Reopen,
                        reason: CalibratedRecordingFailureReason::CalibrationRecordMissing,
                        detail: "the admitted mask disappeared before the reopen".into(),
                    };
                    self.fail_calibrated_recording(failure.clone());
                    return CalibratedRecordingAdvance::Failed(failure);
                }
                let session_generation = plan.session_generation;
                match self.submit_camera_reopen_state_with_id(*configuration) {
                    Ok(request_id) => {
                        if self
                            .update_calibrated_recording(|state| {
                                state.submit_reopen(CalibratedRequest::new(
                                    session_generation,
                                    request_id,
                                ))
                            })
                            .is_err()
                        {
                            return CalibratedRecordingAdvance::Waiting;
                        }
                        CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Reopen)
                    }
                    Err(error) => {
                        let failure = CalibratedRecordingFailure {
                            stage: CalibratedRecordingFailureStage::Reopen,
                            reason: CalibratedRecordingFailureReason::ReopenRejected,
                            detail: error,
                        };
                        self.fail_calibrated_recording(failure.clone());
                        CalibratedRecordingAdvance::Failed(failure)
                    }
                }
            }
            CalibratedRecordingDecision::StartVerification => {
                if state.mask().is_none() {
                    let failure = CalibratedRecordingFailure {
                        stage: CalibratedRecordingFailureStage::Verification,
                        reason: CalibratedRecordingFailureReason::CalibrationRecordMissing,
                        detail: "the admitted mask disappeared before verification".into(),
                    };
                    self.fail_calibrated_recording(failure.clone());
                    return CalibratedRecordingAdvance::Failed(failure);
                }
                match self.start_hot_pixel_baseline() {
                    Ok(generation) => {
                        let transition = self.update_calibrated_recording(|state| {
                            state.begin_verification(generation, Instant::now())
                        });
                        if transition.is_err() {
                            if let Err(error) = self.stop_hot_pixel_baseline() {
                                eprintln!(
                                    "calibrated recording verification rollback stop failed: {error}"
                                );
                            }
                            return CalibratedRecordingAdvance::Waiting;
                        }
                        CalibratedRecordingAdvance::Transitioned(
                            CalibratedRecordingStage::Verification,
                        )
                    }
                    Err(error) => {
                        let failure = CalibratedRecordingFailure {
                            stage: CalibratedRecordingFailureStage::Verification,
                            reason: CalibratedRecordingFailureReason::VerificationCommandFailed,
                            detail: error,
                        };
                        self.fail_calibrated_recording(failure.clone());
                        CalibratedRecordingAdvance::Failed(failure)
                    }
                }
            }
            CalibratedRecordingDecision::CompleteCalibration => {
                if state.mask().is_none() {
                    let failure = CalibratedRecordingFailure {
                        stage: CalibratedRecordingFailureStage::RecordingStart,
                        reason: CalibratedRecordingFailureReason::CalibrationNotCurrent,
                        detail: "the admitted mask disappeared after verification".into(),
                    };
                    self.fail_calibrated_recording(failure.clone());
                    return CalibratedRecordingAdvance::Failed(failure);
                }
                let transition =
                    self.update_calibrated_recording(|state| state.complete_verification());
                if transition.is_err() {
                    return CalibratedRecordingAdvance::Waiting;
                }
                CalibratedRecordingAdvance::Completed
            }
            CalibratedRecordingDecision::StartRecording => {
                if state.mask().is_none() {
                    let failure = CalibratedRecordingFailure {
                        stage: CalibratedRecordingFailureStage::RecordingStart,
                        reason: CalibratedRecordingFailureReason::CalibrationNotCurrent,
                        detail: "the admitted mask disappeared before recording".into(),
                    };
                    self.fail_calibrated_recording(failure.clone());
                    return CalibratedRecordingAdvance::Failed(failure);
                }
                let destination = plan.destination.clone();
                let accumulation_ms = plan.accumulation_ms;
                let transition =
                    self.update_calibrated_recording(|state| state.begin_recording_start());
                if transition.is_err() {
                    return CalibratedRecordingAdvance::Waiting;
                }
                match self.start_recording_with_expected_context(
                    destination,
                    accumulation_ms,
                    Some(&plan.recording_context),
                    None,
                ) {
                    Ok(()) => {
                        let transition = self
                            .update_calibrated_recording(|state| state.complete_recording_start());
                        if transition.is_err() {
                            return CalibratedRecordingAdvance::Waiting;
                        }
                        CalibratedRecordingAdvance::Completed
                    }
                    Err(error) => {
                        let failure = CalibratedRecordingFailure {
                            stage: CalibratedRecordingFailureStage::RecordingStart,
                            reason: CalibratedRecordingFailureReason::RecordingRejected,
                            detail: error,
                        };
                        self.fail_calibrated_recording(failure.clone());
                        CalibratedRecordingAdvance::Failed(failure)
                    }
                }
            }
        }
    }

    pub fn cancel_calibrated_recording(
        &self,
        reason: CalibratedRecordingCancellationReason,
    ) -> Option<CalibratedRecordingCancellation> {
        let (cancellation, generation) = {
            let mut slot = self
                .calibrated_recording
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let state = slot.state_mut();
            let stage = CalibratedRecordingFailureStage::from_stage(state.stage())?;
            let generation = state
                .baseline_generation()
                .or_else(|| state.verification_generation());
            let cancellation = CalibratedRecordingCancellation { stage, reason };
            if let Err(error) = state.cancel(cancellation.clone()) {
                eprintln!("calibrated recording cancellation was rejected: {error}");
                return None;
            }
            (cancellation, generation)
        };
        self.notifications.notify();
        if let Some(generation) = generation
            && self.snapshot().hot_pixel.awaiting_generation() == Some(generation)
        {
            self.cancel_hot_pixel_baseline(
                HotPixelBaselineCancellationReason::CalibratedRecordingStopped,
            );
        }
        Some(cancellation)
    }

    fn update_calibrated_recording<T>(
        &self,
        update: impl FnOnce(&mut CalibratedRecordingState) -> T,
    ) -> T {
        let result = {
            let mut slot = self
                .calibrated_recording
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            update(slot.state_mut())
        };
        self.notifications.notify();
        result
    }

    fn fail_calibrated_recording(&self, failure: CalibratedRecordingFailure) {
        let generation = {
            let mut slot = self
                .calibrated_recording
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let state = slot.state_mut();
            let generation = state
                .baseline_generation()
                .or_else(|| state.verification_generation());
            if !state.is_active() {
                return;
            }
            if state.fail(failure).is_err() {
                return;
            }
            generation
        };
        self.notifications.notify();
        if let Some(generation) = generation
            && self.snapshot().hot_pixel.awaiting_generation() == Some(generation)
        {
            self.cancel_hot_pixel_baseline(
                HotPixelBaselineCancellationReason::CalibratedRecordingStopped,
            );
        }
    }
}
