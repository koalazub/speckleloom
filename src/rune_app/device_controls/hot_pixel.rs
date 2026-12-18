use std::collections::BTreeSet;

use capture_protocol_core::{
    HotPixelBaselineReport, HotPixelCandidateReport, HotPixelProfileState, Source,
    configuration::{self, DeviceSensorConfiguration},
    wire,
};
use native_stream_types::{HotPixelProfile, PixelMaskEncoding};

use super::{
    configuration::SensorConfigurationController,
    error::{DeviceControlsError, HotPixelProfileBlocker},
    observation::{
        DeviceObservation, HotPixelCancellation, RunPhase, WriteLockReason,
        descriptor_live_writable, writes_allowed,
    },
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HotPixelReview {
    #[default]
    Pending,
    Confirmed,
}

impl HotPixelReview {
    pub fn is_confirmed(self) -> bool {
        matches!(self, Self::Confirmed)
    }

    pub fn reset(&mut self) {
        *self = Self::Pending;
    }

    pub fn toggle(&mut self) {
        *self = if self.is_confirmed() {
            Self::Pending
        } else {
            Self::Confirmed
        };
    }
}

#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum HotPixelStartBlocker {
    #[error("Calibrate and Record is active. Use Cancel Calibration Flow to stop it.")]
    ActiveCalibration,
    #[error("Stop the active hot-pixel baseline before starting Calibrate and Record.")]
    ActiveBaseline,
    #[error("Hot-pixel checks need a live camera, not a replay.")]
    ReplaySource,
    #[error("Hot-pixel checks need a live camera, not a synthetic preview.")]
    SyntheticSource,
    #[error("Start a camera preview before checking hot pixels.")]
    NoCameraPreview,
    #[error("The camera session failed. Start a new preview.")]
    CameraSessionFailed,
    #[error("Waiting for the camera to finish connecting.")]
    CameraConnecting,
    #[error("Start a camera preview before checking hot pixels.")]
    CameraNotRunning,
    #[error("{source}")]
    Profile {
        #[source]
        source: HotPixelProfileBlocker,
    },
    #[error("Wait for the camera reconnect before starting a baseline.")]
    Reconnecting,
    #[error(
        "Wait for the pending camera configuration request before starting a baseline. The sensor must stay fixed while measuring."
    )]
    PendingConfiguration,
    #[error("Wait for recording to start or be rejected before checking hot pixels.")]
    RecordingStarting,
    #[error(
        "Stop recording before checking hot pixels. A baseline must run while recording is idle."
    )]
    RecordingActive,
    #[error("Wait for the recording to finish saving before checking hot pixels.")]
    RecordingFlushing,
    #[error("Start a new preview before checking hot pixels.")]
    RecordingCompleted,
    #[error("Start a new preview after the recording error before checking hot pixels.")]
    RecordingFailed,
    #[error("Wait for recording to be confirmed idle before checking hot pixels.")]
    RecordingUnconfirmed,
}

#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum HotPixelApplyBlocker {
    #[error("Run Check Hot Pixels to produce a completed baseline report.")]
    NoBaseline,
    #[error("Wait for the bounded baseline window to finish before applying a mask.")]
    Measuring,
    #[error(
        "The report is stale (generation {report_generation}, requested {requested_generation}). Run Check Hot Pixels again."
    )]
    Stale {
        report_generation: u64,
        requested_generation: u64,
    },
    #[error("A cancelled baseline has no completed candidate window. Run Check Hot Pixels again.")]
    Cancelled { generation: u64 },
    #[error("The camera rejected this baseline ({status}). No mask can be applied from it.")]
    Rejected { status: &'static str },
    #[error("The completed baseline is not usable for a mask: {reason}")]
    Blocked { reason: String },
    #[error("No pixel exceeded the median threshold in this window. There are no slots to apply.")]
    NoCandidates,
    #[error("Select at least one candidate pixel. No slots are selected by default.")]
    NoSelection,
    #[error(
        "Confirm that you reviewed the selected slots and verified the active slot convention with a known pixel."
    )]
    ReviewRequired,
    #[error("Sensor writes are locked: {0}")]
    SensorWritesLocked(WriteLockReason),
    #[error("Wait for the pending camera reconnect before applying a mask.")]
    Reconnecting,
    #[error("Wait for the outstanding camera configuration request to finish.")]
    ConfigurationPending,
    #[error("A matching camera driver-call return is required before submitting another request.")]
    DriverCallReturnRequired,
    #[error("Wait for the camera's current configuration before applying a mask.")]
    ConfigurationUnavailable,
    #[error("Wait for the camera's current configuration to be acknowledged.")]
    AcknowledgedConfigurationUnavailable,
    #[error(
        "Apply or revert other staged sensor changes before applying a hot-pixel mask. This apply submits the complete configuration."
    )]
    OtherSensorChangesStaged,
    #[error("Camera descriptors are unavailable for a pixel-mask update.")]
    CapabilitiesUnavailable,
    #[error("This camera does not describe a writable pixel mask.")]
    PixelMaskDescriptorUnavailable,
    #[error("The pixel mask is not live-writable for this camera.")]
    PixelMaskNotLiveWritable,
    #[error(
        "Calibrate and Record owns the camera configuration request. Apply Selected Mask stays unavailable."
    )]
    CalibratedRecordingActive,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HotPixelReportAssessment {
    NoBaseline,
    Measuring,
    Stale {
        report_generation: u64,
        requested_generation: u64,
    },
    Cancelled {
        generation: u64,
    },
    Rejected {
        status: &'static str,
        detail: String,
        recovery: &'static str,
    },
    Blocked {
        reason: String,
        recovery: &'static str,
    },
    NoCandidates,
    Selectable,
}

impl HotPixelReportAssessment {
    pub fn is_selectable(&self) -> bool {
        matches!(self, Self::Selectable)
    }

    fn non_selectable_blocker(
        &self,
        observation: &DeviceObservation,
    ) -> Option<HotPixelApplyBlocker> {
        match self {
            Self::NoBaseline => Some(HotPixelApplyBlocker::NoBaseline),
            Self::Measuring => Some(HotPixelApplyBlocker::Measuring),
            Self::Stale {
                report_generation,
                requested_generation,
            } => Some(HotPixelApplyBlocker::Stale {
                report_generation: *report_generation,
                requested_generation: *requested_generation,
            }),
            Self::Cancelled { generation } => Some(HotPixelApplyBlocker::Cancelled {
                generation: *generation,
            }),
            Self::Rejected { status, .. } => {
                Some(HotPixelApplyBlocker::Rejected { status: *status })
            }
            Self::Blocked { reason, .. } => Some(HotPixelApplyBlocker::Blocked {
                reason: reason.clone(),
            }),
            Self::NoCandidates => {
                let median_multiplier = match observation
                    .hot_pixel
                    .latest_report
                    .as_ref()
                    .map(hot_pixel_profile_for_report)
                {
                    Some(Ok(profile)) => profile.detection.median_multiplier.to_string(),
                    Some(Err(_)) => "the active".to_owned(),
                    None => "the active".to_owned(),
                };
                Some(HotPixelApplyBlocker::Blocked {
                    reason: format!(
                        "No pixel exceeded {median_multiplier} × the median in this window. There are no slots to apply."
                    ),
                })
            }
            Self::Selectable => None,
        }
    }
}

pub fn hot_pixel_profile_for_report(
    report: &HotPixelBaselineReport,
) -> Result<HotPixelProfile, HotPixelProfileBlocker> {
    match report.profile {
        HotPixelProfileState::Active(profile) => {
            profile
                .mask
                .validate()
                .map_err(|source| HotPixelProfileBlocker::InvalidMaskProfile { source })?;
            profile
                .detection
                .validate()
                .map_err(|source| HotPixelProfileBlocker::InvalidDetectionProfile { source })?;
            if profile.mask.sensor_width != report.sensor_width
                || profile.mask.sensor_height != report.sensor_height
            {
                return Err(HotPixelProfileBlocker::GeometryMismatch {
                    report_width: report.sensor_width,
                    report_height: report.sensor_height,
                    profile_width: profile.mask.sensor_width,
                    profile_height: profile.mask.sensor_height,
                });
            }
            if report.pixel_mask.len() != profile.mask.word_count {
                return Err(HotPixelProfileBlocker::WordCountMismatch {
                    report_words: report.pixel_mask.len(),
                    profile_words: profile.mask.word_count,
                });
            }
            Ok(profile)
        }
        HotPixelProfileState::Legacy => Err(HotPixelProfileBlocker::Legacy),
        HotPixelProfileState::Unsupported { mask, .. } => {
            Err(HotPixelProfileBlocker::Unsupported {
                width: mask.sensor_width,
                height: mask.sensor_height,
            })
        }
    }
}

pub fn hot_pixel_capability_profile(
    observation: &DeviceObservation,
) -> Result<HotPixelProfile, HotPixelProfileBlocker> {
    let Some(capabilities) = observation.device_capabilities.as_ref() else {
        return Err(HotPixelProfileBlocker::CapabilitiesUnavailable);
    };
    match capabilities.hot_pixel_profile {
        HotPixelProfileState::Active(profile) => {
            profile
                .mask
                .validate()
                .map_err(|source| HotPixelProfileBlocker::InvalidMaskProfile { source })?;
            profile
                .detection
                .validate()
                .map_err(|source| HotPixelProfileBlocker::InvalidDetectionProfile { source })?;
            Ok(profile)
        }
        HotPixelProfileState::Legacy => Err(HotPixelProfileBlocker::Legacy),
        HotPixelProfileState::Unsupported { mask, .. } => {
            Err(HotPixelProfileBlocker::Unsupported {
                width: mask.sensor_width,
                height: mask.sensor_height,
            })
        }
    }
}

pub fn hot_pixel_profile_for_observation(
    observation: &DeviceObservation,
) -> Result<HotPixelProfile, HotPixelProfileBlocker> {
    if let Some(report) = observation.hot_pixel.latest_report.as_ref() {
        return hot_pixel_profile_for_report(report);
    }
    hot_pixel_capability_profile(observation)
}

pub fn hot_pixel_selection_limit(profile: HotPixelProfile) -> usize {
    profile.mask.maximum_entries
}

pub fn hot_pixel_assessment_copy(
    assessment: &HotPixelReportAssessment,
    profile: Option<HotPixelProfile>,
) -> String {
    let median_multiplier = profile.map_or_else(
        || "the configured".to_owned(),
        |profile| profile.detection.median_multiplier.to_string(),
    );
    let slot_count = profile.map_or_else(
        || "configured".to_owned(),
        |profile| profile.mask.maximum_entries.to_string(),
    );
    match assessment {
        HotPixelReportAssessment::NoBaseline => {
            "No baseline has run. Check Hot Pixels uses a bounded idle window with preview live and no recording. No mask slots are selected by default.".into()
        }
        HotPixelReportAssessment::Measuring => {
            "Measuring the idle window. The detector never applies its proposal. The report is final after the window closes or Stop Check.".into()
        }
        HotPixelReportAssessment::Stale {
            report_generation,
            requested_generation,
        } => format!(
            "Stale report: generation {report_generation} does not belong to request {requested_generation}. Nothing can be applied. Run Check Hot Pixels again."
        ),
        HotPixelReportAssessment::Cancelled { generation } => format!(
            "Baseline generation {generation} was cancelled. There is no completed window. Run Check Hot Pixels again."
        ),
        HotPixelReportAssessment::Rejected {
            status,
            detail,
            recovery,
        } => format!("{status}: {detail} {recovery}"),
        HotPixelReportAssessment::Blocked { reason, recovery } => {
            format!("Not usable for a mask: {reason} {recovery}")
        }
        HotPixelReportAssessment::NoCandidates => {
            format!(
                "Completed, but no pixel exceeded {median_multiplier} × the median in this window. There are no slots to select or apply."
            )
        }
        HotPixelReportAssessment::Selectable => {
            format!(
                "Completed. Select only pixels you accept for this camera and session. The {slot_count}-slot proposal is not applied automatically."
            )
        }
    }
}

fn hot_pixel_degenerate_baseline_reason(
    report: &HotPixelBaselineReport,
    profile: HotPixelProfile,
) -> Option<String> {
    if report.window_duration_us == 0 {
        return Some(
            "The baseline window has zero sensor duration, so its rates cannot be interpreted."
                .into(),
        );
    }
    if report.sampled_event_count == 0 {
        return Some(
            "The baseline saw no sensor events, so the median is absent rather than low.".into(),
        );
    }
    if !report.median_rate_hz.is_finite() || report.median_rate_hz <= 0.0 {
        return Some(format!(
            "The median pixel rate is {} over {}. A zero median makes the {} × median threshold flag ordinary dark pixels instead of defects.",
            crate::rune_ui::format_rate_hz(Some(report.median_rate_hz)),
            crate::rune_ui::format_count(
                Some(report.sampled_event_count),
                crate::rune_ui::CountUnit::Events
            ),
            profile.detection.median_multiplier
        ));
    }
    if !report.threshold_rate_hz.is_finite() || report.threshold_rate_hz <= 0.0 {
        return Some(
            "The candidate threshold is zero, so ordinary pixels would be presented as defects."
                .into(),
        );
    }
    if report.sensor_width != profile.mask.sensor_width
        || report.sensor_height != profile.mask.sensor_height
    {
        return Some(format!(
            "The mask is defined for the {} × {} sensor profile. This report is {} × {}.",
            profile.mask.sensor_width,
            profile.mask.sensor_height,
            report.sensor_width,
            report.sensor_height
        ));
    }
    let candidate_limit_u32 = u32::try_from(profile.detection.candidate_limit).unwrap_or(u32::MAX);
    if report.overflow_count > candidate_limit_u32 {
        let qualifying = u64::from(report.candidate_count) + u64::from(report.overflow_count);
        return Some(format!(
            "The baseline flagged {} pixels, with {} beyond the {} candidate slots in the detection profile. That candidate flood is consistent with scene activity or a degenerate median, not a reviewable defect list.",
            crate::rune_ui::format_count(Some(qualifying), crate::rune_ui::CountUnit::None),
            crate::rune_ui::format_count(
                Some(u64::from(report.overflow_count)),
                crate::rune_ui::CountUnit::None
            ),
            profile.detection.candidate_limit
        ));
    }
    None
}

pub fn hot_pixel_report_assessment(
    report: Option<&HotPixelBaselineReport>,
    requested_generation: u64,
) -> HotPixelReportAssessment {
    let Some(report) = report else {
        return HotPixelReportAssessment::NoBaseline;
    };
    if report.generation != requested_generation || requested_generation == 0 {
        return HotPixelReportAssessment::Stale {
            report_generation: report.generation,
            requested_generation,
        };
    }
    let profile = match hot_pixel_profile_for_report(report) {
        Ok(profile) => profile,
        Err(blocker) => {
            return HotPixelReportAssessment::Blocked {
                reason: blocker.to_string(),
                recovery: "Use a camera and worker that publish a supported hot-pixel mask profile, then run Check Hot Pixels again.",
            };
        }
    };
    match report.status {
        wire::HotPixelBaselineStatus::Idle => HotPixelReportAssessment::NoBaseline,
        wire::HotPixelBaselineStatus::Running => HotPixelReportAssessment::Measuring,
        wire::HotPixelBaselineStatus::Cancelled => HotPixelReportAssessment::Cancelled {
            generation: report.generation,
        },
        wire::HotPixelBaselineStatus::RejectedStaleGeneration => {
            HotPixelReportAssessment::Rejected {
                status: "Stale baseline request",
                detail: format!(
                    "The camera rejected generation {} as stale or already superseded.",
                    report.generation
                ),
                recovery: "Run Check Hot Pixels again so the camera receives a new generation.",
            }
        }
        wire::HotPixelBaselineStatus::RejectedAlreadyRunning => {
            HotPixelReportAssessment::Rejected {
                status: "Baseline already running",
                detail: "The camera is already measuring a hot-pixel baseline.".into(),
                recovery: "Stop the running check, then start another when recording is idle.",
            }
        }
        wire::HotPixelBaselineStatus::RejectedUnknownGeneration => {
            HotPixelReportAssessment::Rejected {
                status: "Unknown baseline generation",
                detail: format!(
                    "The camera has no active baseline for generation {}.",
                    report.generation
                ),
                recovery: "Run Check Hot Pixels again. A stale window cannot be finished.",
            }
        }
        wire::HotPixelBaselineStatus::RejectedNotIdle => HotPixelReportAssessment::Rejected {
            status: "Recording was not idle",
            detail: "The camera rejected the baseline because a recording was requested or active."
                .into(),
            recovery: "Stop recording, wait for it to flush and close, then run Check Hot Pixels again.",
        },
        wire::HotPixelBaselineStatus::RejectedGeometry => HotPixelReportAssessment::Rejected {
            status: "Baseline geometry rejected",
            detail: "The camera rejected the report geometry for its pixel-count buffer.".into(),
            recovery: "Restart the camera preview with a supported camera, then run the check again.",
        },
        wire::HotPixelBaselineStatus::Completed => {
            let Some(reason) = hot_pixel_degenerate_baseline_reason(report, profile) else {
                if report.candidate_count == 0 {
                    return HotPixelReportAssessment::NoCandidates;
                }
                return HotPixelReportAssessment::Selectable;
            };
            HotPixelReportAssessment::Blocked {
                reason,
                recovery: "Use a longer baseline with a stable, nonzero median. Cover the aperture for a dark defect run, then check again. Do not apply a mask from this report.",
            }
        }
    }
}

pub fn hot_pixel_cancellation_copy(cancellation: HotPixelCancellation) -> String {
    format!(
        "Baseline generation {} was cancelled because {}. No sensor setting changed. Run Check Hot Pixels again once the camera is ready.",
        cancellation.generation,
        cancellation.reason.copy()
    )
}

pub fn hot_pixel_start_blocker(
    observation: &DeviceObservation,
    calibrated_active: bool,
) -> Option<HotPixelStartBlocker> {
    if calibrated_active {
        return Some(HotPixelStartBlocker::ActiveCalibration);
    }
    if observation.hot_pixel.is_running() {
        return None;
    }
    if observation.source != Some(Source::Camera) {
        return Some(match observation.source {
            Some(Source::Replay) => HotPixelStartBlocker::ReplaySource,
            Some(Source::Synthetic) => HotPixelStartBlocker::SyntheticSource,
            Some(Source::Camera) | None => HotPixelStartBlocker::NoCameraPreview,
        });
    }
    if observation.phase == RunPhase::Error {
        return Some(HotPixelStartBlocker::CameraSessionFailed);
    }
    if !observation.camera_ready || observation.phase == RunPhase::Starting {
        return Some(HotPixelStartBlocker::CameraConnecting);
    }
    if observation.phase != RunPhase::Running {
        return Some(HotPixelStartBlocker::CameraNotRunning);
    }
    if let Err(blocker) = hot_pixel_capability_profile(observation) {
        return Some(HotPixelStartBlocker::Profile { source: blocker });
    }
    if observation.pending_camera_reopen {
        return Some(HotPixelStartBlocker::Reconnecting);
    }
    if observation.pending_configuration_request.is_some() {
        return Some(HotPixelStartBlocker::PendingConfiguration);
    }
    match observation.recording_phase_for_writes() {
        Some(wire::RecordingPhase::Idle) => None,
        Some(wire::RecordingPhase::Starting) => Some(HotPixelStartBlocker::RecordingStarting),
        Some(wire::RecordingPhase::Recording) => Some(HotPixelStartBlocker::RecordingActive),
        Some(wire::RecordingPhase::Flushing) => Some(HotPixelStartBlocker::RecordingFlushing),
        Some(wire::RecordingPhase::Completed) => Some(HotPixelStartBlocker::RecordingCompleted),
        Some(wire::RecordingPhase::Failed) => Some(HotPixelStartBlocker::RecordingFailed),
        None => Some(HotPixelStartBlocker::RecordingUnconfirmed),
    }
}

pub fn hot_pixel_apply_blocker(
    observation: &DeviceObservation,
    controller: &SensorConfigurationController,
    workflow: &HotPixelWorkflow,
    calibrated_active: bool,
) -> Option<HotPixelApplyBlocker> {
    if calibrated_active {
        return Some(HotPixelApplyBlocker::CalibratedRecordingActive);
    }
    let assessment = workflow.assessment(observation);
    if let Some(blocker) = assessment.non_selectable_blocker(observation) {
        return Some(blocker);
    }
    if workflow.selection.is_empty() {
        return Some(HotPixelApplyBlocker::NoSelection);
    }
    if !workflow.review.is_confirmed() {
        return Some(HotPixelApplyBlocker::ReviewRequired);
    }
    if !writes_allowed(observation) {
        return Some(HotPixelApplyBlocker::SensorWritesLocked(
            observation
                .sensor_write_lock_reason()
                .unwrap_or(WriteLockReason::RecordingUnconfirmed),
        ));
    }
    if observation.pending_camera_reopen {
        return Some(HotPixelApplyBlocker::Reconnecting);
    }
    if controller.pending_for_ui(observation).is_some() {
        return Some(HotPixelApplyBlocker::ConfigurationPending);
    }
    if controller.submitted_request().is_some() && !controller.may_submit_after_result(observation)
    {
        return Some(HotPixelApplyBlocker::DriverCallReturnRequired);
    }
    let Some(draft) = controller.configuration() else {
        return Some(HotPixelApplyBlocker::ConfigurationUnavailable);
    };
    let Some(acknowledged) = controller
        .applied()
        .or(observation.acknowledged_configuration.as_ref())
    else {
        return Some(HotPixelApplyBlocker::AcknowledgedConfigurationUnavailable);
    };
    let mut comparison = draft.clone();
    comparison.pixel_mask = acknowledged.pixel_mask.clone();
    if comparison != *acknowledged {
        return Some(HotPixelApplyBlocker::OtherSensorChangesStaged);
    }
    let Some(capabilities) = observation.device_capabilities.as_ref() else {
        return Some(HotPixelApplyBlocker::CapabilitiesUnavailable);
    };
    let Some(descriptor) = capabilities
        .attributes
        .iter()
        .find(|attribute| attribute.id == wire::AttributeId::PixelMask)
    else {
        return Some(HotPixelApplyBlocker::PixelMaskDescriptorUnavailable);
    };
    if !descriptor_live_writable(descriptor) {
        return Some(HotPixelApplyBlocker::PixelMaskNotLiveWritable);
    }
    None
}

pub fn hot_pixel_mask_words(
    candidates: &[&HotPixelCandidateReport],
    profile: HotPixelProfile,
) -> Result<Vec<u64>, DeviceControlsError> {
    profile
        .mask
        .validate()
        .map_err(|source| HotPixelProfileBlocker::InvalidMaskProfile { source })?;
    if candidates.is_empty() {
        return Err(DeviceControlsError::HotPixelApplyBlocked {
            blocker: HotPixelApplyBlocker::NoSelection,
        });
    }
    let limit = hot_pixel_selection_limit(profile);
    if candidates.len() > limit {
        return Err(DeviceControlsError::HotPixelSelectionOverflow {
            limit,
            selected: candidates.len(),
        });
    }
    let mut words = vec![0_u64; profile.mask.word_count];
    let mut seen = BTreeSet::new();
    for (slot, candidate) in candidates.iter().enumerate() {
        if !seen.insert((candidate.x, candidate.y)) {
            return Err(DeviceControlsError::HotPixelDuplicateCandidate {
                x: candidate.x,
                y: candidate.y,
            });
        }
        profile
            .mask
            .place_pixel(&mut words, slot, candidate.x, candidate.y)
            .map_err(|source| DeviceControlsError::HotPixelMaskPacking {
                x: candidate.x,
                y: candidate.y,
                source,
            })?;
    }
    Ok(words)
}

pub fn hot_pixel_dominant_share(report: &HotPixelBaselineReport) -> Option<f64> {
    let dominant = report.candidates.first()?;
    if report.sampled_event_count == 0 {
        return None;
    }
    Some(dominant.event_count as f64 / report.sampled_event_count as f64)
}

pub fn hot_pixel_summary_text(
    report: &HotPixelBaselineReport,
    requested_generation: u64,
    selection: &BTreeSet<(u16, u16)>,
) -> String {
    let assessment = hot_pixel_report_assessment(Some(report), requested_generation);
    let profile = report.profile.active();
    let median_multiplier = profile.map_or_else(
        || "profile unavailable".to_owned(),
        |profile| format!("{} ×", profile.detection.median_multiplier),
    );
    let candidate_limit = profile.map_or_else(
        || "reported".to_owned(),
        |profile| profile.detection.candidate_limit.to_string(),
    );
    let profile_copy = match report.profile {
        HotPixelProfileState::Active(profile) => {
            super::observation::hot_pixel_profile_summary(profile)
        }
        HotPixelProfileState::Legacy => {
            "legacy report without a pixel-mask profile. Selection and apply are unavailable."
                .into()
        }
        HotPixelProfileState::Unsupported { mask, .. } => format!(
            "unsupported pixel masks for the reported {} × {} geometry. Selection and apply are unavailable.",
            mask.sensor_width, mask.sensor_height
        ),
    };
    let mut lines = vec![
        format!("Hot-pixel baseline generation {}", report.generation),
        format!("Status: {:?}. Assessment: {:?}", report.status, assessment),
        format!("Mask profile: {profile_copy}"),
        format!(
            "Window: {} (sensor clock). Sampled events: {}",
            crate::rune_ui::format_duration(Some(crate::rune_ui::DurationInput::Microseconds(
                u128::from(report.window_duration_us)
            ))),
            crate::rune_ui::format_count(
                Some(report.sampled_event_count),
                crate::rune_ui::CountUnit::None
            )
        ),
        format!(
            "Median pixel rate: {}. Threshold ({median_multiplier} median): {}",
            crate::rune_ui::format_rate_hz(Some(report.median_rate_hz)),
            crate::rune_ui::format_rate_hz(Some(report.threshold_rate_hz))
        ),
        format!(
            "Candidates captured: {}. Beyond {candidate_limit} candidate slots: {}",
            crate::rune_ui::format_count(
                Some(u64::from(report.candidate_count)),
                crate::rune_ui::CountUnit::None
            ),
            crate::rune_ui::format_count(
                Some(u64::from(report.overflow_count)),
                crate::rune_ui::CountUnit::None
            )
        ),
    ];
    if let Some(dominant) = report.candidates.first() {
        let share = hot_pixel_dominant_share(report).unwrap_or(0.0) * 100.0;
        let multiple = if report.median_rate_hz > 0.0 {
            dominant.rate_hz / report.median_rate_hz
        } else {
            0.0
        };
        lines.push(format!(
            "Dominant pixel: ({}, {}), {}, {}, {:.1} × median, {:.3}% of sampled events",
            dominant.x,
            dominant.y,
            crate::rune_ui::format_count(
                Some(dominant.event_count),
                crate::rune_ui::CountUnit::Events
            ),
            crate::rune_ui::format_rate_hz(Some(dominant.rate_hz)),
            multiple,
            share
        ));
    }
    lines.push(format!(
        "Selected slots: {} (none selected by default)",
        if selection.is_empty() {
            "0".to_owned()
        } else {
            selection
                .iter()
                .map(|(x, y)| format!("({x}, {y})"))
                .collect::<Vec<_>>()
                .join(", ")
        }
    ));
    let convention = match profile {
        Some(profile) => match profile.mask.encoding {
            PixelMaskEncoding::RowMajorCode { index_offset } => format!(
                "Slot convention: {} × {}, {} entries across {} × {}-bit words, code = x + y × {} + {index_offset}. The native updater flips the sensor row when decoding, so orientation must be verified with a known pixel before applying.",
                profile.mask.sensor_width,
                profile.mask.sensor_height,
                profile.mask.maximum_entries,
                profile.mask.word_count,
                profile.mask.word_bits,
                profile.mask.sensor_width
            ),
            PixelMaskEncoding::PackedCoordinateList => format!(
                "Slot convention: {} × {}, {} entries across {} × {}-bit words, packed coordinate codes. Verify the coordinate fields and orientation with a known pixel before applying.",
                profile.mask.sensor_width,
                profile.mask.sensor_height,
                profile.mask.maximum_entries,
                profile.mask.word_count,
                profile.mask.word_bits
            ),
            PixelMaskEncoding::Bitmap => format!(
                "Slot convention: {} × {} bitmap mask across {} × {}-bit words. Verify the bitmap orientation with a known pixel before applying.",
                profile.mask.sensor_width,
                profile.mask.sensor_height,
                profile.mask.word_count,
                profile.mask.word_bits
            ),
            PixelMaskEncoding::Unsupported => {
                "Slot convention: unsupported by the active mask profile.".to_owned()
            }
        },
        None => "Slot convention: unavailable because the report has no supported mask profile."
            .to_owned(),
    };
    lines.push(convention);
    lines.join("\n")
}

#[derive(Clone, Debug, PartialEq)]
pub struct HotPixelCalibrationSlot {
    pub slot: usize,
    pub x: u16,
    pub y: u16,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HotPixelMaskApplication {
    pub pre_mask_report: HotPixelBaselineReport,
    pub selected_slots: Vec<HotPixelCalibrationSlot>,
    pub applied_mask_words: Vec<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PreparedHotPixelMask {
    pub application: HotPixelMaskApplication,
    pub draft: DeviceSensorConfiguration,
    pub original: DeviceSensorConfiguration,
    pub selected_count: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HotPixelWorkflow {
    pub selection: BTreeSet<(u16, u16)>,
    pub selection_generation: u64,
    pub review: HotPixelReview,
    pub observed_cancellation_generation: Option<u64>,
    pub profile: Option<HotPixelProfile>,
    pub requested_generation: u64,
    pub next_generation: u64,
    pub awaiting_generation: Option<u64>,
    pub stop_requested: bool,
    pub message: String,
}

impl Default for HotPixelWorkflow {
    fn default() -> Self {
        Self {
            selection: BTreeSet::new(),
            selection_generation: 0,
            review: HotPixelReview::Pending,
            observed_cancellation_generation: None,
            profile: None,
            requested_generation: 0,
            next_generation: 1,
            awaiting_generation: None,
            stop_requested: false,
            message: "No hot-pixel baseline has run in this session. No mask slots are selected by default.".into(),
        }
    }
}

impl HotPixelWorkflow {
    pub fn is_awaiting(&self, observation: &DeviceObservation) -> bool {
        self.awaiting_generation.is_some() || observation.hot_pixel.is_running()
    }

    pub fn synchronize(&mut self, observation: &DeviceObservation) {
        self.profile = match hot_pixel_capability_profile(observation) {
            Ok(profile) => Some(profile),
            Err(_) => match observation
                .hot_pixel
                .latest_report
                .as_ref()
                .map(hot_pixel_profile_for_report)
            {
                Some(Ok(profile)) => Some(profile),
                Some(Err(_)) | None => None,
            },
        };
        let report_generation = observation
            .hot_pixel
            .latest_report
            .as_ref()
            .map(|report| report.generation)
            .unwrap_or(0);
        if report_generation != self.selection_generation {
            self.selection_generation = report_generation;
            self.selection.clear();
            self.review.reset();
        }
        if let Some(cancellation) = observation.hot_pixel.cancellation()
            && self.observed_cancellation_generation != Some(cancellation.generation)
        {
            self.observed_cancellation_generation = Some(cancellation.generation);
            self.message = hot_pixel_cancellation_copy(cancellation);
        }
        if let Some(generation) = observation.hot_pixel.awaiting_generation() {
            self.awaiting_generation = Some(generation);
            self.stop_requested = observation.hot_pixel.stop_requested();
        } else if let Some(awaiting) = self.awaiting_generation {
            let report_terminal =
                observation
                    .hot_pixel
                    .latest_report
                    .as_ref()
                    .is_some_and(|report| {
                        report.generation >= awaiting
                            && report.status != wire::HotPixelBaselineStatus::Running
                    });
            let cancelled = observation
                .hot_pixel
                .cancellation()
                .is_some_and(|cancellation| cancellation.generation >= awaiting);
            let rejected = observation.hot_pixel.failure_message().is_some();
            let progressed = observation.hot_pixel.requested_generation >= awaiting;
            if report_terminal || cancelled || rejected || progressed {
                self.awaiting_generation = None;
                self.stop_requested = false;
            }
        }
        if observation.hot_pixel.requested_generation > self.requested_generation {
            self.requested_generation = observation.hot_pixel.requested_generation;
        }
    }

    pub fn assessment(&self, observation: &DeviceObservation) -> HotPixelReportAssessment {
        let requested = if self.requested_generation > 0 {
            self.requested_generation
        } else {
            observation.hot_pixel.requested_generation
        };
        hot_pixel_report_assessment(observation.hot_pixel.latest_report.as_ref(), requested)
    }

    pub fn selected_candidates<'a>(
        &self,
        report: &'a HotPixelBaselineReport,
    ) -> Vec<&'a HotPixelCandidateReport> {
        report
            .candidates
            .iter()
            .filter(|candidate| self.selection.contains(&(candidate.x, candidate.y)))
            .collect()
    }

    pub fn toggle_candidate(
        &mut self,
        x: u16,
        y: u16,
        observation: &DeviceObservation,
    ) -> Result<bool, DeviceControlsError> {
        let Some(report) = observation.hot_pixel.latest_report.as_ref() else {
            return Err(DeviceControlsError::HotPixelApplyBlocked {
                blocker: HotPixelApplyBlocker::NoBaseline,
            });
        };
        if !report
            .candidates
            .iter()
            .any(|candidate| candidate.x == x && candidate.y == y)
        {
            return Err(DeviceControlsError::HotPixelCandidateUnknown { x, y });
        }
        let assessment = self.assessment(observation);
        if !assessment.is_selectable() {
            return Err(DeviceControlsError::HotPixelApplyBlocked {
                blocker: assessment
                    .non_selectable_blocker(observation)
                    .unwrap_or(HotPixelApplyBlocker::NoCandidates),
            });
        }
        let limit = match self.profile.map(hot_pixel_selection_limit) {
            Some(limit) => limit,
            None => match hot_pixel_profile_for_report(report) {
                Ok(profile) => hot_pixel_selection_limit(profile),
                Err(_) => 0,
            },
        };
        if self.selection.remove(&(x, y)) {
            self.review.reset();
            return Ok(false);
        }
        if self.selection.len() >= limit {
            return Err(DeviceControlsError::HotPixelSelectionLimit { limit });
        }
        self.selection.insert((x, y));
        self.review.reset();
        Ok(true)
    }

    pub fn clear_selection(&mut self) {
        self.selection.clear();
        self.review.reset();
        self.message = "Cleared all hot-pixel slot selections.".into();
    }

    pub fn toggle_review(
        &mut self,
        observation: &DeviceObservation,
    ) -> Result<(), DeviceControlsError> {
        let assessment = self.assessment(observation);
        if !assessment.is_selectable() {
            return Err(DeviceControlsError::HotPixelApplyBlocked {
                blocker: assessment
                    .non_selectable_blocker(observation)
                    .unwrap_or(HotPixelApplyBlocker::NoCandidates),
            });
        }
        if self.selection.is_empty() {
            return Err(DeviceControlsError::HotPixelApplyBlocked {
                blocker: HotPixelApplyBlocker::NoSelection,
            });
        }
        self.review.toggle();
        Ok(())
    }

    pub fn prepare_mask_application(
        &self,
        observation: &DeviceObservation,
        controller: &SensorConfigurationController,
        calibrated_active: bool,
    ) -> Result<PreparedHotPixelMask, DeviceControlsError> {
        if let Some(blocker) =
            hot_pixel_apply_blocker(observation, controller, self, calibrated_active)
        {
            return Err(DeviceControlsError::HotPixelApplyBlocked { blocker });
        }
        let report = observation.hot_pixel.latest_report.as_ref().ok_or(
            DeviceControlsError::HotPixelApplyBlocked {
                blocker: HotPixelApplyBlocker::NoBaseline,
            },
        )?;
        let profile = hot_pixel_profile_for_report(report)?;
        let selected = self.selected_candidates(report);
        let words = hot_pixel_mask_words(&selected, profile)?;
        if words.len() != profile.mask.word_count {
            return Err(DeviceControlsError::HotPixelMaskWordCount {
                expected: profile.mask.word_count,
                actual: words.len(),
            });
        }
        let selected_slots = selected
            .iter()
            .enumerate()
            .map(|(slot, candidate)| HotPixelCalibrationSlot {
                slot,
                x: candidate.x,
                y: candidate.y,
            })
            .collect();
        let application = HotPixelMaskApplication {
            pre_mask_report: report.clone(),
            selected_slots,
            applied_mask_words: words.clone(),
        };
        let original = controller
            .configuration()
            .cloned()
            .ok_or(DeviceControlsError::CameraConfigurationNotAvailable)?;
        let mut draft = original.clone();
        draft.pixel_mask = words;
        configuration::validate_sensor_configuration(&draft, None)
            .map_err(|source| DeviceControlsError::Configuration { source })?;
        Ok(PreparedHotPixelMask {
            application,
            draft,
            original,
            selected_count: selected.len(),
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CalibratedRecordingStage {
    #[default]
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
    pub const fn label(self) -> &'static str {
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

    pub const fn is_active(self) -> bool {
        matches!(
            self,
            Self::Baseline | Self::Apply | Self::Reopen | Self::Verification | Self::RecordingStart
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HotPixelMaskSelection {
    Dominant,
    Detected,
    Selected(BTreeSet<(u16, u16)>),
}

impl HotPixelMaskSelection {
    pub fn copy(&self) -> String {
        match self {
            Self::Dominant => "dominant ranked pixel".into(),
            Self::Detected => "all detected candidates".into(),
            Self::Selected(selection) => {
                let coordinates = selection
                    .iter()
                    .take(8)
                    .map(|(x, y)| format!("({x}, {y})"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let suffix = if selection.len() > 8 {
                    format!(" … +{} more", selection.len() - 8)
                } else {
                    String::new()
                };
                format!(
                    "{} selected slot(s): {coordinates}{suffix}",
                    selection.len()
                )
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CalibratedRecordingPlan {
    pub destination: String,
    pub accumulation_ms: u32,
    pub selection: HotPixelMaskSelection,
    pub verify_post_mask: bool,
    pub start_recording: bool,
    pub session_generation: u64,
    pub profile: HotPixelProfile,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CalibratedRecordingFlow {
    pub stage: CalibratedRecordingStage,
    pub plan: Option<CalibratedRecordingPlan>,
    pub message: String,
}

impl Default for CalibratedRecordingFlow {
    fn default() -> Self {
        Self {
            stage: CalibratedRecordingStage::Idle,
            plan: None,
            message: "Calibrate and Record is not running. The manual Check Hot Pixels and Apply Selected Mask controls stay independent.".into(),
        }
    }
}

impl CalibratedRecordingFlow {
    pub fn is_active(&self) -> bool {
        self.stage.is_active()
    }

    pub fn begin(&mut self, plan: CalibratedRecordingPlan) {
        self.stage = CalibratedRecordingStage::Baseline;
        self.message = format!(
            "Calibrate and Record: Hot-pixel baseline in progress. Destination: {}. Selection: {}. Recording starts only after post-mask verification for the reopened session and applied mask.",
            plan.destination,
            plan.selection.copy()
        );
        self.plan = Some(plan);
    }

    pub fn update(&mut self, stage: CalibratedRecordingStage, detail: Option<String>) {
        self.stage = stage;
        let stage_label = stage.label();
        if let Some(plan) = self.plan.as_ref() {
            match stage {
                CalibratedRecordingStage::Completed => {
                    self.message = if plan.start_recording {
                        format!(
                            "Recording start submitted for {} with the preserved context and applied mask. Post-mask verification is current for the reopened camera session.",
                            plan.destination
                        )
                    } else {
                        "Hot-pixel calibration completed: mask applied, camera reopened and verified. Recording was not started.".into()
                    };
                }
                CalibratedRecordingStage::Failed => {
                    self.message = detail.unwrap_or_else(|| {
                        "Calibrate and Record stopped without a failure reason.".into()
                    });
                }
                CalibratedRecordingStage::Cancelled => {
                    self.message = detail.unwrap_or_else(|| {
                        "Calibrate and Record was cancelled before recording started.".into()
                    });
                }
                CalibratedRecordingStage::Idle => self.message = "Calibrate and Record is not running. The manual Check Hot Pixels and Apply Selected Mask controls stay independent.".into(),
                _ => {
                    self.message = format!(
                        "Calibrate and Record: {stage_label} in progress. Destination: {}. Selection: {}.",
                        plan.destination,
                        plan.selection.copy()
                    );
                }
            }
        } else {
            self.message = format!("Calibrate and Record: {stage_label}.");
        }
    }

    pub fn cancel(&mut self, reason: &str) {
        self.stage = CalibratedRecordingStage::Cancelled;
        self.message =
            format!("Calibrate and Record cancelled because {reason}. Recording was not started.");
    }
}
