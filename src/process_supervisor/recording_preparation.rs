use super::*;

pub const CALIBRATION_PREPARATION_TIMEOUT: Duration = Duration::from_secs(60);
pub const DISPLAY_DARKEN_TIMEOUT: Duration = Duration::from_secs(15);
pub const BENCH_ARM_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, PartialEq)]
pub struct RecordingPreparationContext {
    pub destination: String,
    pub accumulation_ms: u32,
    pub recording_context: RecordingContext,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RecordingPreparationPlan {
    pub calibrate_hot_pixels: bool,
    pub darken_displays: bool,
    pub instrument_targets: native_instruments::BenchInstrumentTargets,
    pub preset: native_instruments::BenchPreset,
}

impl RecordingPreparationPlan {
    pub fn validate(&self) -> Result<(), String> {
        validate_bench_preset_for_targets(self.instrument_targets, &self.preset)
    }

    pub(super) fn preparation_requirements(&self) -> app_service_core::PreparationRequirements {
        app_service_core::PreparationRequirements::new(
            self.calibrate_hot_pixels,
            self.darken_displays,
            !self.instrument_targets.is_empty(),
        )
    }

    pub(super) fn preparation_step_enabled(&self, step: app_service_core::PreparationStep) -> bool {
        let requirements = self.preparation_requirements();
        match step {
            app_service_core::PreparationStep::CalibrateHotPixels => {
                requirements.calibrate_hot_pixels
            }
            app_service_core::PreparationStep::DarkenDisplays => requirements.darken_displays,
            app_service_core::PreparationStep::ArmBench => requirements.arm_bench,
        }
    }

    pub fn requires_async_preparation(&self) -> bool {
        self.preparation_requirements().any()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingPreparationStage {
    Idle,
    CalibratingHotPixels,
    DarkeningDisplays,
    ArmingBench,
    Failed,
    Cancelled,
}

impl RecordingPreparationStage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::CalibratingHotPixels => "Calibrating hot pixels",
            Self::DarkeningDisplays => "Darkening bench displays",
            Self::ArmingBench => "Arming bench instruments",
            Self::Failed => "Failed",
            Self::Cancelled => "Cancelled",
        }
    }

    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::CalibratingHotPixels | Self::DarkeningDisplays | Self::ArmingBench
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum RecordingPreparationSnapshot {
    #[default]
    Idle,
    CalibratingHotPixels {
        destination: String,
    },
    DarkeningDisplays {
        destination: String,
    },
    ArmingBench {
        destination: String,
        targets: native_instruments::BenchInstrumentTargets,
        preset_summary: String,
    },
    Failed {
        stage: RecordingPreparationStage,
        message: String,
    },
    Cancelled {
        stage: RecordingPreparationStage,
        message: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingPreparationOutcome {
    Started,
    Failed,
}

pub fn prepared_start_result(snapshot: RecordingPreparationSnapshot) -> Result<(), String> {
    match snapshot {
        RecordingPreparationSnapshot::Failed { message, .. }
        | RecordingPreparationSnapshot::Cancelled { message, .. } => Err(message),
        RecordingPreparationSnapshot::Idle
        | RecordingPreparationSnapshot::CalibratingHotPixels { .. }
        | RecordingPreparationSnapshot::DarkeningDisplays { .. }
        | RecordingPreparationSnapshot::ArmingBench { .. } => Ok(()),
    }
}

impl RecordingPreparationSnapshot {
    pub fn stage(&self) -> RecordingPreparationStage {
        match self {
            Self::Idle => RecordingPreparationStage::Idle,
            Self::CalibratingHotPixels { .. } => RecordingPreparationStage::CalibratingHotPixels,
            Self::DarkeningDisplays { .. } => RecordingPreparationStage::DarkeningDisplays,
            Self::ArmingBench { .. } => RecordingPreparationStage::ArmingBench,
            Self::Failed { .. } => RecordingPreparationStage::Failed,
            Self::Cancelled { .. } => RecordingPreparationStage::Cancelled,
        }
    }

    pub fn is_active(&self) -> bool {
        self.stage().is_active()
    }

    pub fn message(&self) -> Option<&str> {
        match self {
            Self::Failed { message, .. } | Self::Cancelled { message, .. } => Some(message),
            Self::Idle
            | Self::CalibratingHotPixels { .. }
            | Self::DarkeningDisplays { .. }
            | Self::ArmingBench { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BenchArmToken {
    AwaitingSubmission { request_id: u64 },
    Submitted { request_id: u64, generation: u64 },
}

impl BenchArmToken {
    pub(super) fn is_valid(self) -> bool {
        match self {
            Self::AwaitingSubmission { request_id } => request_id > 0,
            Self::Submitted {
                request_id,
                generation,
            } => request_id > 0 && generation > 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingPreparationTransitionError {
    from: RecordingPreparationStage,
    event: &'static str,
}

impl Display for RecordingPreparationTransitionError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "invalid recording preparation transition: {} while {:?}",
            self.event, self.from
        )
    }
}

impl std::error::Error for RecordingPreparationTransitionError {}

pub enum RecordingPreparationEvent {
    StartCalibrating {
        context: RecordingPreparationContext,
        plan: RecordingPreparationPlan,
        calibration_started_at: Instant,
        deadline: Instant,
    },
    StartDarkening {
        context: RecordingPreparationContext,
        plan: RecordingPreparationPlan,
        deadline: Instant,
    },
    StartArming {
        context: RecordingPreparationContext,
        plan: RecordingPreparationPlan,
        generation: BenchArmToken,
        deadline: Instant,
    },
    AdvanceToDarkening {
        deadline: Instant,
    },
    AdvanceToArming {
        generation: BenchArmToken,
        deadline: Instant,
    },
    RecordArmGeneration {
        request_id: u64,
        generation: u64,
    },
    Complete,
    Fail {
        message: String,
    },
    Cancel {
        message: String,
    },
    Reset,
}

impl RecordingPreparationEvent {
    fn name(&self) -> &'static str {
        match self {
            Self::StartCalibrating { .. } => "start-calibrating",
            Self::StartDarkening { .. } => "start-darkening",
            Self::StartArming { .. } => "start-arming",
            Self::AdvanceToDarkening { .. } => "advance-to-darkening",
            Self::AdvanceToArming { .. } => "advance-to-arming",
            Self::RecordArmGeneration { .. } => "record-arm-generation",
            Self::Complete => "complete",
            Self::Fail { .. } => "fail",
            Self::Cancel { .. } => "cancel",
            Self::Reset => "reset",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum RecordingPreparation {
    #[default]
    Idle,
    CalibratingHotPixels {
        context: RecordingPreparationContext,
        plan: RecordingPreparationPlan,
        calibration_started_at: Instant,
        deadline: Instant,
    },
    DarkeningDisplays {
        context: RecordingPreparationContext,
        plan: RecordingPreparationPlan,
        deadline: Instant,
    },
    ArmingBench {
        context: RecordingPreparationContext,
        plan: RecordingPreparationPlan,
        generation: BenchArmToken,
        deadline: Instant,
    },
    Failed {
        stage: RecordingPreparationStage,
        message: String,
    },
    Cancelled {
        stage: RecordingPreparationStage,
        message: String,
    },
}

impl RecordingPreparation {
    pub(super) fn stage(&self) -> RecordingPreparationStage {
        match self {
            Self::Idle => RecordingPreparationStage::Idle,
            Self::CalibratingHotPixels { .. } => RecordingPreparationStage::CalibratingHotPixels,
            Self::DarkeningDisplays { .. } => RecordingPreparationStage::DarkeningDisplays,
            Self::ArmingBench { .. } => RecordingPreparationStage::ArmingBench,
            Self::Failed { .. } => RecordingPreparationStage::Failed,
            Self::Cancelled { .. } => RecordingPreparationStage::Cancelled,
        }
    }

    pub(super) fn is_active(&self) -> bool {
        self.stage().is_active()
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        match self {
            Self::CalibratingHotPixels { deadline, .. }
            | Self::DarkeningDisplays { deadline, .. }
            | Self::ArmingBench { deadline, .. } => Some(*deadline),
            Self::Idle | Self::Failed { .. } | Self::Cancelled { .. } => None,
        }
    }

    pub(super) fn snapshot(&self) -> RecordingPreparationSnapshot {
        match self {
            Self::Idle => RecordingPreparationSnapshot::Idle,
            Self::CalibratingHotPixels { context, .. } => {
                RecordingPreparationSnapshot::CalibratingHotPixels {
                    destination: context.destination.clone(),
                }
            }
            Self::DarkeningDisplays { context, .. } => {
                RecordingPreparationSnapshot::DarkeningDisplays {
                    destination: context.destination.clone(),
                }
            }
            Self::ArmingBench { context, plan, .. } => RecordingPreparationSnapshot::ArmingBench {
                destination: context.destination.clone(),
                targets: plan.instrument_targets,
                preset_summary: bench_preset_summary(plan.instrument_targets, &plan.preset),
            },
            Self::Failed { stage, message } => RecordingPreparationSnapshot::Failed {
                stage: *stage,
                message: message.clone(),
            },
            Self::Cancelled { stage, message } => RecordingPreparationSnapshot::Cancelled {
                stage: *stage,
                message: message.clone(),
            },
        }
    }

    pub(super) fn transition(
        &mut self,
        event: RecordingPreparationEvent,
    ) -> Result<(), RecordingPreparationTransitionError> {
        let from = self.stage();
        let event_name = event.name();
        let invalid = || RecordingPreparationTransitionError {
            from,
            event: event_name,
        };
        match event {
            RecordingPreparationEvent::StartCalibrating {
                context,
                plan,
                calibration_started_at,
                deadline,
            } => {
                if self.is_active()
                    || !plan.preparation_step_enabled(
                        app_service_core::PreparationStep::CalibrateHotPixels,
                    )
                    || plan.validate().is_err()
                    || deadline < calibration_started_at
                {
                    return Err(invalid());
                }
                *self = Self::CalibratingHotPixels {
                    context,
                    plan,
                    calibration_started_at,
                    deadline,
                };
                Ok(())
            }
            RecordingPreparationEvent::StartDarkening {
                context,
                plan,
                deadline,
            } => {
                if self.is_active()
                    || !plan
                        .preparation_step_enabled(app_service_core::PreparationStep::DarkenDisplays)
                    || plan.validate().is_err()
                {
                    return Err(invalid());
                }
                *self = Self::DarkeningDisplays {
                    context,
                    plan,
                    deadline,
                };
                Ok(())
            }
            RecordingPreparationEvent::StartArming {
                context,
                plan,
                generation,
                deadline,
            } => {
                if self.is_active()
                    || plan
                        .preparation_step_enabled(app_service_core::PreparationStep::DarkenDisplays)
                    || !plan.preparation_step_enabled(app_service_core::PreparationStep::ArmBench)
                    || !generation.is_valid()
                    || plan.validate().is_err()
                {
                    return Err(invalid());
                }
                *self = Self::ArmingBench {
                    context,
                    plan,
                    generation,
                    deadline,
                };
                Ok(())
            }
            RecordingPreparationEvent::AdvanceToDarkening { deadline } => {
                let current = std::mem::take(self);
                match current {
                    Self::CalibratingHotPixels { context, plan, .. } if plan.darken_displays => {
                        *self = Self::DarkeningDisplays {
                            context,
                            plan,
                            deadline,
                        };
                        Ok(())
                    }
                    other => {
                        *self = other;
                        Err(invalid())
                    }
                }
            }
            RecordingPreparationEvent::AdvanceToArming {
                generation,
                deadline,
            } => {
                if !generation.is_valid() {
                    return Err(invalid());
                }
                let current = std::mem::take(self);
                match current {
                    Self::CalibratingHotPixels { context, plan, .. }
                        if !plan.darken_displays && !plan.instrument_targets.is_empty() =>
                    {
                        *self = Self::ArmingBench {
                            context,
                            plan,
                            generation,
                            deadline,
                        };
                        Ok(())
                    }
                    Self::DarkeningDisplays { context, plan, .. }
                        if !plan.instrument_targets.is_empty() =>
                    {
                        *self = Self::ArmingBench {
                            context,
                            plan,
                            generation,
                            deadline,
                        };
                        Ok(())
                    }
                    other => {
                        *self = other;
                        Err(invalid())
                    }
                }
            }
            RecordingPreparationEvent::RecordArmGeneration {
                request_id,
                generation,
            } => {
                if request_id == 0 || generation == 0 {
                    return Err(invalid());
                }
                match self {
                    Self::ArmingBench {
                        generation: token, ..
                    } => {
                        if matches!(
                            *token,
                            BenchArmToken::AwaitingSubmission {
                                request_id: pending
                            } if pending == request_id
                        ) {
                            *token = BenchArmToken::Submitted {
                                request_id,
                                generation,
                            };
                            Ok(())
                        } else {
                            Err(invalid())
                        }
                    }
                    _ => Err(invalid()),
                }
            }
            RecordingPreparationEvent::Complete => match self {
                Self::CalibratingHotPixels { plan, .. }
                    if !plan.darken_displays && plan.instrument_targets.is_empty() =>
                {
                    *self = Self::Idle;
                    Ok(())
                }
                Self::DarkeningDisplays { plan, .. } if plan.instrument_targets.is_empty() => {
                    *self = Self::Idle;
                    Ok(())
                }
                Self::ArmingBench {
                    generation: BenchArmToken::Submitted { .. },
                    ..
                } => {
                    *self = Self::Idle;
                    Ok(())
                }
                _ => Err(invalid()),
            },
            RecordingPreparationEvent::Fail { message } => {
                if !self.is_active() {
                    return Err(invalid());
                }
                *self = Self::Failed {
                    stage: from,
                    message,
                };
                Ok(())
            }
            RecordingPreparationEvent::Cancel { message } => {
                if !self.is_active() {
                    return Err(invalid());
                }
                *self = Self::Cancelled {
                    stage: from,
                    message,
                };
                Ok(())
            }
            RecordingPreparationEvent::Reset => {
                if self.is_active() {
                    return Err(invalid());
                }
                *self = Self::Idle;
                Ok(())
            }
        }
    }
}

pub enum BenchArmLookup {
    Pending,
    Assigned { request_id: u64, generation: u64 },
    Failed(String),
}

impl Supervisor {
    pub fn recording_preparation(&self) -> RecordingPreparationSnapshot {
        self.recording_preparation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .state()
            .snapshot()
    }

    pub fn is_recording_preparation_active(&self) -> bool {
        self.recording_preparation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .state()
            .is_active()
    }

    pub fn recording_preparation_deadline(&self) -> Option<Instant> {
        self.recording_preparation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .state()
            .deadline()
    }

    pub fn start_prepared_recording(
        &self,
        context: RecordingPreparationContext,
        plan: RecordingPreparationPlan,
    ) -> Result<(), String> {
        self.flush_pending_bench_setup();
        plan.validate()?;
        if context.destination.is_empty()
            || context.destination.len() > 4096
            || context.destination.chars().any(char::is_control)
        {
            return Err(
                "recording destination requires nonempty text of at most 4096 bytes without control characters"
                    .into(),
            );
        }
        if context.accumulation_ms > 10_000 {
            return Err("recording accumulation exceeds 10000 ms".into());
        }
        context.recording_context.validate()?;
        if self.is_recording_preparation_active() {
            return Err("Recording preparation is already active.".into());
        }
        if self.calibrated_recording().is_active() {
            return Err("Calibrate and Record is already active.".into());
        }
        let snapshot = self.snapshot();
        source_ready_for_recording(&snapshot)?;
        if recording_locked(&snapshot) {
            return Err("Recording state is unavailable or already active.".into());
        }
        if snapshot.pending_configuration_request.is_some() || snapshot.pending_camera_reopen {
            return Err("Wait for the camera settings request before starting a recording.".into());
        }
        if snapshot.recording_context != context.recording_context {
            return Err(
                "The recording context changed before recording preparation could start.".into(),
            );
        }
        let recorded_path = snapshot
            .diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.recording.path.as_deref());
        if recording_destination_matches(recorded_path, Some(context.destination.as_str())) {
            return Err("Choose a new recording destination; this path was already used.".into());
        }
        let control_is_inactive = match self.control.lock() {
            Ok(guard) => guard.is_none(),
            Err(error) => {
                return Err(format!("capture control is unavailable: {error}"));
            }
        };
        if control_is_inactive {
            return Err("capture is not active".into());
        }
        let needs_calibration =
            plan.calibrate_hot_pixels && !snapshot.hot_pixel_calibration.is_current();
        if needs_calibration {
            if snapshot.source != Some(capture_protocol::Source::Camera) {
                return Err(
                    "Hot-pixel calibration requires a ready, running camera preview.".into(),
                );
            }
            if snapshot.hot_pixel.is_running() {
                return Err(
                    "Stop the active hot-pixel baseline before starting prepared recording.".into(),
                );
            }
            let capabilities = snapshot
                .device_capabilities
                .as_ref()
                .ok_or_else(|| "camera capabilities are unavailable for calibration".to_owned())?;
            hot_pixel_active_profile(capabilities.hot_pixel_profile).map_err(|error| {
                format!("Hot-pixel calibration requires an active mask profile: {error}")
            })?;
            let has_session = snapshot
                .configuration_state
                .as_ref()
                .is_some_and(|state| state.session_generation > 0);
            if !has_session {
                return Err("the active camera session is unavailable".into());
            }
            let now = Instant::now();
            {
                let mut slot = self
                    .recording_preparation
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                slot.state_mut()
                    .transition(RecordingPreparationEvent::StartCalibrating {
                        context: context.clone(),
                        plan,
                        calibration_started_at: now,
                        deadline: now + CALIBRATION_PREPARATION_TIMEOUT,
                    })
                    .map_err(|error| error.to_string())?;
            }
            self.notifications.notify();
            if let Err(error) = self.start_calibrated_recording_inner(
                context.destination,
                context.accumulation_ms,
                HotPixelMaskSelection::Detected,
                true,
                false,
            ) {
                self.fail_recording_preparation(error.clone());
                return Err(error);
            }
            return prepared_start_result(self.advance_recording_preparation());
        }
        if plan.darken_displays {
            let deadline = Instant::now() + DISPLAY_DARKEN_TIMEOUT;
            {
                let mut slot = self
                    .recording_preparation
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                slot.state_mut()
                    .transition(RecordingPreparationEvent::StartDarkening {
                        context,
                        plan,
                        deadline,
                    })
                    .map_err(|error| error.to_string())?;
            }
            self.notifications.notify();
            self.bench_record_event(BenchEvent::SetDesired(BenchDesired::On));
            return prepared_start_result(self.advance_recording_preparation());
        }
        if !plan.instrument_targets.is_empty() {
            let request_id = self
                .bench
                .next_arm_request_id
                .fetch_add(1, Ordering::SeqCst);
            let deadline = Instant::now() + BENCH_ARM_TIMEOUT;
            {
                let mut slot = self
                    .recording_preparation
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                slot.state_mut()
                    .transition(RecordingPreparationEvent::StartArming {
                        context,
                        plan,
                        generation: BenchArmToken::AwaitingSubmission { request_id },
                        deadline,
                    })
                    .map_err(|error| error.to_string())?;
            }
            self.notifications.notify();
            self.bench_record_event(BenchEvent::SetSetup(BenchSetupDesired::Arm {
                request_id,
                targets: plan.instrument_targets,
                preset: plan.preset,
            }));
            return prepared_start_result(self.advance_recording_preparation());
        }
        if plan.calibrate_hot_pixels && !snapshot.hot_pixel_calibration.is_current() {
            return Err("Hot-pixel calibration is not current.".into());
        }
        self.start_recording_with_expected_context(
            context.destination,
            context.accumulation_ms,
            Some(&context.recording_context),
            None,
        )
    }

    pub fn advance_recording_preparation(&self) -> RecordingPreparationSnapshot {
        let already_advancing = {
            let mut slot = self
                .recording_preparation
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            !slot.begin_advance()
        };
        if already_advancing {
            return self.recording_preparation();
        }
        let snapshot = {
            let _guard = AdvanceGuard(self.recording_preparation.as_ref());
            self.advance_recording_preparation_inner()
        };
        if !snapshot.is_active() {
            self.flush_pending_bench_setup();
        }
        snapshot
    }

    fn advance_recording_preparation_inner(&self) -> RecordingPreparationSnapshot {
        loop {
            let state = self
                .recording_preparation
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .state()
                .clone();
            match state {
                RecordingPreparation::Idle
                | RecordingPreparation::Failed { .. }
                | RecordingPreparation::Cancelled { .. } => return state.snapshot(),
                RecordingPreparation::CalibratingHotPixels {
                    context,
                    plan,
                    calibration_started_at,
                    deadline,
                } => {
                    let snapshot = self.snapshot();
                    if let Err(reason) = source_ready_for_recording(&snapshot) {
                        self.cancel_calibrated_recording(
                            CalibratedRecordingCancellationReason::SourceNotReady,
                        );
                        return self.fail_recording_preparation(reason);
                    }
                    if snapshot.recording_context != context.recording_context {
                        self.cancel_calibrated_recording(
                            CalibratedRecordingCancellationReason::OperatorRequested,
                        );
                        return self.fail_recording_preparation(
                            "Recording context changed during hot-pixel calibration.".into(),
                        );
                    }
                    let now = Instant::now();
                    if now >= deadline
                        || now.saturating_duration_since(calibration_started_at)
                            >= CALIBRATION_PREPARATION_TIMEOUT
                    {
                        self.cancel_calibrated_recording(
                            CalibratedRecordingCancellationReason::OperatorRequested,
                        );
                        return self.fail_recording_preparation(
                            "Timed out waiting for hot-pixel calibration to complete.".into(),
                        );
                    }
                    match self.advance_calibrated_recording() {
                        CalibratedRecordingAdvance::Waiting
                        | CalibratedRecordingAdvance::Transitioned(_) => {
                            return self.recording_preparation();
                        }
                        CalibratedRecordingAdvance::Failed(failure) => {
                            return self.fail_recording_preparation(failure.to_string());
                        }
                        CalibratedRecordingAdvance::Cancelled(cancellation) => {
                            return self.cancel_recording_preparation_internal(cancellation.copy());
                        }
                        CalibratedRecordingAdvance::Inactive => {
                            return self.fail_recording_preparation(
                                "Hot-pixel calibration became inactive before completing.".into(),
                            );
                        }
                        CalibratedRecordingAdvance::Completed => {
                            let snapshot = self.snapshot();
                            if let Err(reason) = source_ready_for_recording(&snapshot) {
                                return self.fail_recording_preparation(reason);
                            }
                            if snapshot.recording_context != context.recording_context {
                                return self.fail_recording_preparation(
                                    "Recording context changed during hot-pixel calibration."
                                        .into(),
                                );
                            }
                            if !snapshot.hot_pixel_calibration.is_current() {
                                return self.fail_recording_preparation(
                                    "Hot-pixel calibration completed without current verification."
                                        .into(),
                                );
                            }
                            if plan.darken_displays {
                                let next_deadline = Instant::now() + DISPLAY_DARKEN_TIMEOUT;
                                if self
                                    .transition_recording_preparation(
                                        RecordingPreparationEvent::AdvanceToDarkening {
                                            deadline: next_deadline,
                                        },
                                    )
                                    .is_err()
                                {
                                    return self.recording_preparation();
                                }
                                self.bench_record_event(BenchEvent::SetDesired(BenchDesired::On));
                                continue;
                            }
                            if !plan.instrument_targets.is_empty() {
                                if recording_locked(&snapshot)
                                    || snapshot.pending_configuration_request.is_some()
                                    || snapshot.pending_camera_reopen
                                {
                                    return self.fail_recording_preparation(
                                        "Capture became unavailable before arming bench instruments."
                                            .into(),
                                    );
                                }
                                let request_id = self
                                    .bench
                                    .next_arm_request_id
                                    .fetch_add(1, Ordering::SeqCst);
                                let next_deadline = Instant::now() + BENCH_ARM_TIMEOUT;
                                if self
                                    .transition_recording_preparation(
                                        RecordingPreparationEvent::AdvanceToArming {
                                            generation: BenchArmToken::AwaitingSubmission {
                                                request_id,
                                            },
                                            deadline: next_deadline,
                                        },
                                    )
                                    .is_err()
                                {
                                    return self.recording_preparation();
                                }
                                self.bench_record_event(BenchEvent::SetSetup(
                                    BenchSetupDesired::Arm {
                                        request_id,
                                        targets: plan.instrument_targets,
                                        preset: plan.preset,
                                    },
                                ));
                                continue;
                            }
                            match self.finalize_recording_preparation(&context, &plan, None) {
                                RecordingPreparationOutcome::Started
                                | RecordingPreparationOutcome::Failed => {}
                            }
                            return self.recording_preparation();
                        }
                    }
                }
                RecordingPreparation::DarkeningDisplays {
                    context,
                    plan,
                    deadline,
                } => {
                    let snapshot = self.snapshot();
                    if let Err(reason) = source_ready_for_recording(&snapshot) {
                        return self.fail_recording_preparation(reason);
                    }
                    if snapshot.recording_context != context.recording_context {
                        return self.fail_recording_preparation(
                            "Recording context changed while darkening bench displays.".into(),
                        );
                    }
                    if plan.calibrate_hot_pixels && !snapshot.hot_pixel_calibration.is_current() {
                        return self.fail_recording_preparation(
                            "Hot-pixel calibration is no longer current.".into(),
                        );
                    }
                    let bench = self.bench_state();
                    let settled = {
                        let lifecycle = self
                            .bench
                            .lifecycle
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        match &*lifecycle {
                            BenchLifecycle::Failed { message, .. } => {
                                let message = message.clone();
                                drop(lifecycle);
                                return self.fail_recording_preparation(message);
                            }
                            BenchLifecycle::Stopped { .. } => {
                                drop(lifecycle);
                                return self.fail_recording_preparation(
                                    "Bench instruments stopped before displays were verified dark."
                                        .into(),
                                );
                            }
                            BenchLifecycle::Starting { .. } => {
                                drop(lifecycle);
                                if Instant::now() >= deadline {
                                    return self.fail_recording_preparation(
                                        "Timed out waiting for bench displays to verify dark over USB."
                                            .into(),
                                    );
                                }
                                return self.recording_preparation();
                            }
                            BenchLifecycle::Active { watermark, .. } => {
                                watermark.is_displays_off_settled()
                            }
                        }
                    };
                    match self.bench_display_gate(true, &bench) {
                        Ok(()) => {
                            if !self.bench_displays_required() {
                                self.bench_record_event(BenchEvent::SetDesired(BenchDesired::On));
                            }
                            if !plan.instrument_targets.is_empty() {
                                if recording_locked(&snapshot)
                                    || snapshot.pending_configuration_request.is_some()
                                    || snapshot.pending_camera_reopen
                                {
                                    return self.fail_recording_preparation(
                                        "Capture became unavailable before arming bench instruments."
                                            .into(),
                                    );
                                }
                                let request_id = self
                                    .bench
                                    .next_arm_request_id
                                    .fetch_add(1, Ordering::SeqCst);
                                let next_deadline = Instant::now() + BENCH_ARM_TIMEOUT;
                                if self
                                    .transition_recording_preparation(
                                        RecordingPreparationEvent::AdvanceToArming {
                                            generation: BenchArmToken::AwaitingSubmission {
                                                request_id,
                                            },
                                            deadline: next_deadline,
                                        },
                                    )
                                    .is_err()
                                {
                                    return self.recording_preparation();
                                }
                                self.bench_record_event(BenchEvent::SetSetup(
                                    BenchSetupDesired::Arm {
                                        request_id,
                                        targets: plan.instrument_targets,
                                        preset: plan.preset,
                                    },
                                ));
                                continue;
                            }
                            match self.finalize_recording_preparation(&context, &plan, None) {
                                RecordingPreparationOutcome::Started
                                | RecordingPreparationOutcome::Failed => {}
                            }
                            return self.recording_preparation();
                        }
                        Err(display_error) => {
                            let terminal_display_failure = matches!(
                                bench.wavegen_display,
                                native_instruments::InstrumentDisplayState::Unreachable
                                    | native_instruments::InstrumentDisplayState::Failed { .. }
                            ) || matches!(
                                bench.scope_display,
                                native_instruments::InstrumentDisplayState::Unreachable
                                    | native_instruments::InstrumentDisplayState::Failed { .. }
                            );
                            if settled && terminal_display_failure {
                                return self.fail_recording_preparation(display_error);
                            }
                            if Instant::now() >= deadline {
                                return self.fail_recording_preparation(
                                    "Timed out waiting for bench displays to verify dark over USB."
                                        .into(),
                                );
                            }
                            return self.recording_preparation();
                        }
                    }
                }
                RecordingPreparation::ArmingBench {
                    context,
                    plan,
                    generation,
                    deadline,
                } => {
                    let snapshot = self.snapshot();
                    if let Err(reason) = source_ready_for_recording(&snapshot) {
                        return self.fail_recording_preparation(reason);
                    }
                    if snapshot.recording_context != context.recording_context {
                        return self.fail_recording_preparation(
                            "Recording context changed while arming bench instruments.".into(),
                        );
                    }
                    if plan.calibrate_hot_pixels && !snapshot.hot_pixel_calibration.is_current() {
                        return self.fail_recording_preparation(
                            "Hot-pixel calibration is no longer current.".into(),
                        );
                    }
                    let bench = self.bench_state();
                    if plan.darken_displays
                        && let Err(display_error) = self.bench_display_gate(true, &bench)
                    {
                        return self.fail_recording_preparation(display_error);
                    }
                    let expected_generation = match self.resolve_bench_arm_generation(generation) {
                        BenchArmLookup::Pending => {
                            if Instant::now() >= deadline {
                                return self.fail_recording_preparation(
                                    "Timed out waiting for bench instruments to arm over USB."
                                        .into(),
                                );
                            }
                            return self.recording_preparation();
                        }
                        BenchArmLookup::Assigned {
                            request_id,
                            generation: assigned,
                        } => {
                            if matches!(generation, BenchArmToken::AwaitingSubmission { .. })
                                && self
                                    .transition_recording_preparation(
                                        RecordingPreparationEvent::RecordArmGeneration {
                                            request_id,
                                            generation: assigned,
                                        },
                                    )
                                    .is_err()
                            {
                                return self.recording_preparation();
                            }
                            assigned
                        }
                        BenchArmLookup::Failed(message) => {
                            return self.fail_recording_preparation(message);
                        }
                    };
                    if bench.setup_generation < expected_generation {
                        if Instant::now() >= deadline {
                            return self.fail_recording_preparation(
                                "Timed out waiting for bench instruments to verify over USB."
                                    .into(),
                            );
                        }
                        return self.recording_preparation();
                    }
                    if let Err(setup_error) = native_instruments::recording_setup_gate(
                        plan.instrument_targets,
                        expected_generation,
                        &plan.preset,
                        &bench,
                    ) {
                        return self.fail_recording_preparation(setup_error);
                    }
                    match self.finalize_recording_preparation(
                        &context,
                        &plan,
                        Some(expected_generation),
                    ) {
                        RecordingPreparationOutcome::Started
                        | RecordingPreparationOutcome::Failed => {}
                    }
                    return self.recording_preparation();
                }
            }
        }
    }

    pub fn cancel_recording_preparation(&self) -> Result<(), String> {
        self.cancel_recording_preparation_with_message("Recording preparation cancelled.".into())
    }

    pub(super) fn cancel_recording_preparation_with_message(
        &self,
        message: String,
    ) -> Result<(), String> {
        let (was_calibrating, arming_plan) = {
            let mut slot = self
                .recording_preparation
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let preparation = slot.state_mut();
            let was_calibrating =
                preparation.stage() == RecordingPreparationStage::CalibratingHotPixels;
            let arming_plan = match &*preparation {
                RecordingPreparation::ArmingBench { plan, .. } => Some(*plan),
                RecordingPreparation::Idle
                | RecordingPreparation::CalibratingHotPixels { .. }
                | RecordingPreparation::DarkeningDisplays { .. }
                | RecordingPreparation::Failed { .. }
                | RecordingPreparation::Cancelled { .. } => None,
            };
            preparation
                .transition(RecordingPreparationEvent::Cancel { message })
                .map_err(|error| error.to_string())?;
            (was_calibrating, arming_plan)
        };
        if was_calibrating {
            self.cancel_calibrated_recording(
                CalibratedRecordingCancellationReason::OperatorRequested,
            );
        }
        if let Some(plan) = arming_plan {
            self.fence_preparation_arm(plan);
        }
        self.restore_bench_displays_after_recording();
        self.flush_pending_bench_setup();
        self.notifications.notify();
        Ok(())
    }

    fn fence_preparation_arm(&self, plan: RecordingPreparationPlan) {
        if plan.instrument_targets.is_empty() || self.pending_bench_setup_is_off() {
            return;
        }
        let stage_off = {
            let lifecycle = self
                .bench
                .lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match &*lifecycle {
                BenchLifecycle::Active {
                    handle,
                    recording: BenchRecordingPhase::Standby,
                    ..
                } => {
                    handle.cancel_all_pending_arms();
                    true
                }
                BenchLifecycle::Starting { .. } => true,
                BenchLifecycle::Stopped { .. }
                | BenchLifecycle::Failed { .. }
                | BenchLifecycle::Active {
                    recording: BenchRecordingPhase::DarkenedForRecording,
                    ..
                } => false,
            }
        };
        if stage_off {
            self.bench_record_event(BenchEvent::SetSetup(BenchSetupDesired::Stage {
                targets: plan.instrument_targets,
                preset: plan.preset,
            }));
            self.notifications.notify();
        }
    }

    fn cancel_recording_preparation_internal(
        &self,
        message: String,
    ) -> RecordingPreparationSnapshot {
        if let Err(error) = self.cancel_recording_preparation_with_message(message)
            && self.is_recording_preparation_active()
        {
            eprintln!("recording preparation cancellation failed: {error}");
        }
        self.recording_preparation()
    }

    pub(super) fn transition_recording_preparation(
        &self,
        event: RecordingPreparationEvent,
    ) -> Result<(), RecordingPreparationTransitionError> {
        let result = {
            let mut slot = self
                .recording_preparation
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            slot.state_mut().transition(event)
        };
        if result.is_ok() {
            self.notifications.notify();
        }
        result
    }

    fn fail_recording_preparation(&self, message: String) -> RecordingPreparationSnapshot {
        let arming_plan = {
            let slot = self
                .recording_preparation
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match slot.state() {
                RecordingPreparation::ArmingBench { plan, .. } => Some(*plan),
                RecordingPreparation::Idle
                | RecordingPreparation::CalibratingHotPixels { .. }
                | RecordingPreparation::DarkeningDisplays { .. }
                | RecordingPreparation::Failed { .. }
                | RecordingPreparation::Cancelled { .. } => None,
            }
        };
        if let Err(error) =
            self.transition_recording_preparation(RecordingPreparationEvent::Fail { message })
        {
            eprintln!("recording preparation failure transition rejected: {error}");
        }
        if let Some(plan) = arming_plan {
            self.fence_preparation_arm(plan);
        }
        self.restore_bench_displays_after_recording();
        self.flush_pending_bench_setup();
        self.recording_preparation()
    }

    fn resolve_bench_arm_generation(&self, token: BenchArmToken) -> BenchArmLookup {
        let lifecycle = self
            .bench
            .lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match &*lifecycle {
            BenchLifecycle::Failed { message, .. } => BenchArmLookup::Failed(message.clone()),
            BenchLifecycle::Stopped { .. } => BenchArmLookup::Failed(
                "Bench instruments stopped before arming completed.".to_owned(),
            ),
            BenchLifecycle::Starting { arm_submission, .. }
            | BenchLifecycle::Active { arm_submission, .. } => match token {
                BenchArmToken::Submitted {
                    request_id,
                    generation,
                } => BenchArmLookup::Assigned {
                    request_id,
                    generation,
                },
                BenchArmToken::AwaitingSubmission { request_id } => match arm_submission {
                    BenchArmSubmission::Pending { request_id: active } if *active == request_id => {
                        BenchArmLookup::Pending
                    }
                    BenchArmSubmission::Submitted {
                        request_id: active,
                        generation,
                    } if *active == request_id => BenchArmLookup::Assigned {
                        request_id,
                        generation: *generation,
                    },
                    BenchArmSubmission::Failed {
                        request_id: active,
                        message,
                    } if *active == request_id => BenchArmLookup::Failed(message.clone()),
                    _ => BenchArmLookup::Failed(
                        "Bench arm request was superseded before verification completed."
                            .to_owned(),
                    ),
                },
            },
        }
    }

    fn fail_prepared_recording(&self, message: String) -> RecordingPreparationOutcome {
        self.fail_recording_preparation(message);
        RecordingPreparationOutcome::Failed
    }

    fn finalize_recording_preparation(
        &self,
        context: &RecordingPreparationContext,
        plan: &RecordingPreparationPlan,
        expected_generation: Option<u64>,
    ) -> RecordingPreparationOutcome {
        let snapshot = self.snapshot();
        if let Err(reason) = source_ready_for_recording(&snapshot) {
            return self.fail_prepared_recording(reason);
        }
        if recording_locked(&snapshot) {
            return self.fail_prepared_recording(
                "Recording state is unavailable or already active.".into(),
            );
        }
        if snapshot.pending_configuration_request.is_some() || snapshot.pending_camera_reopen {
            return self.fail_prepared_recording(
                "Wait for the camera settings request before starting a recording.".into(),
            );
        }
        if snapshot.recording_context != context.recording_context {
            return self.fail_prepared_recording(
                "Recording context changed before recording could start.".into(),
            );
        }
        if plan.calibrate_hot_pixels && !snapshot.hot_pixel_calibration.is_current() {
            return self
                .fail_prepared_recording("Hot-pixel calibration is no longer current.".into());
        }
        let bench = self.bench_state();
        if plan.darken_displays
            && let Err(display_error) = self.bench_display_gate(true, &bench)
        {
            return self.fail_prepared_recording(display_error);
        }
        if !plan.instrument_targets.is_empty() {
            let Some(generation) = expected_generation else {
                return self.fail_prepared_recording(
                    "Bench setup verification generation is missing.".into(),
                );
            };
            if let Err(setup_error) = native_instruments::recording_setup_gate(
                plan.instrument_targets,
                generation,
                &plan.preset,
                &bench,
            ) {
                return self.fail_prepared_recording(setup_error);
            }
        }
        match self.start_recording_with_expected_context(
            context.destination.clone(),
            context.accumulation_ms,
            Some(&context.recording_context),
            expected_generation,
        ) {
            Ok(()) => {
                if let Err(error) =
                    self.transition_recording_preparation(RecordingPreparationEvent::Complete)
                {
                    eprintln!(
                        "recording preparation completion transition rejected after start: {error}"
                    );
                }
                RecordingPreparationOutcome::Started
            }
            Err(error) => self.fail_prepared_recording(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::RecordingPreparationPlan;
    use app_service_core::{
        PreparationRequirements, PreparationStep, PreparationTracker, Settings,
    };

    #[test]
    fn preparation_plan_requirements_match_shared_settings_and_tracker_order() {
        let plan = RecordingPreparationPlan {
            calibrate_hot_pixels: true,
            darken_displays: true,
            instrument_targets: native_instruments::BenchInstrumentTargets::Both,
            preset: native_instruments::BenchPreset::default(),
        };
        let settings = Settings {
            auto_setup_bench: true,
            auto_setup_hot_pixel_calibration: true,
            darken_bench_displays: true,
            auto_setup_wavegen: true,
            auto_setup_scope: true,
            ..Settings::default()
        };
        let requirements = plan.preparation_requirements();
        assert_eq!(requirements, settings.hardware_requirements().preparation());
        assert!(plan.requires_async_preparation());
        let mut tracker = PreparationTracker::new(requirements);
        assert_eq!(
            tracker.next_step(),
            Some(PreparationStep::CalibrateHotPixels)
        );
        assert!(plan.preparation_step_enabled(PreparationStep::CalibrateHotPixels));
        tracker
            .complete(PreparationStep::CalibrateHotPixels)
            .expect("recording preparation test operation");
        assert_eq!(tracker.next_step(), Some(PreparationStep::DarkenDisplays));
        assert!(plan.preparation_step_enabled(PreparationStep::DarkenDisplays));
        tracker
            .complete(PreparationStep::DarkenDisplays)
            .expect("recording preparation test operation");
        assert_eq!(tracker.next_step(), Some(PreparationStep::ArmBench));
        assert!(plan.preparation_step_enabled(PreparationStep::ArmBench));
        tracker
            .complete(PreparationStep::ArmBench)
            .expect("recording preparation test operation");
        assert!(tracker.is_ready());
        let empty = RecordingPreparationPlan {
            calibrate_hot_pixels: false,
            darken_displays: false,
            instrument_targets: native_instruments::BenchInstrumentTargets::None,
            preset: native_instruments::BenchPreset::default(),
        };
        assert_eq!(
            empty.preparation_requirements(),
            PreparationRequirements::default()
        );
        assert!(!empty.requires_async_preparation());
    }
}
