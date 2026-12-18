use super::model::{
    DeviceControlsController, hot_pixel_idle, sensor_write_lock_reason, writes_allowed,
};
use crate::capture_protocol::{
    HotPixelBaselineReport, HotPixelCandidateReport, HotPixelProfileState,
    configuration::DeviceSensorConfiguration, wire,
};
use crate::process_supervisor::{
    CalibratedRecordingStage, CalibratedRecordingState, HotPixelBaselineCancellation,
    HotPixelBaselineCancellationReason, HotPixelCalibrationInvalidationReason,
    HotPixelCalibrationSlot, HotPixelCalibrationStatus, HotPixelCalibrationUnavailableReason,
    HotPixelMaskApplication, HotPixelMaskSelection, Phase, Snapshot,
};
use crate::ui_design;
use native_stream_types::{HotPixelProfile, PixelMaskEncoding, PixelMaskProfile};
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum HotPixelReportAssessment {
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
    pub(super) fn is_selectable(&self) -> bool {
        matches!(self, Self::Selectable)
    }

    fn non_selectable_reason(&self, snapshot: &Snapshot) -> Option<String> {
        let reason = match self {
            Self::NoBaseline => {
                "Run Check Hot Pixels to produce a completed baseline report.".into()
            }
            Self::Measuring => {
                "Wait for the bounded baseline window to finish before applying a mask.".into()
            }
            Self::Stale {
                report_generation,
                requested_generation,
            } => format!(
                "The report is stale (generation {report_generation}, requested {requested_generation}). Run Check Hot Pixels again."
            ),
            Self::Cancelled { .. } => {
                "A cancelled baseline has no completed candidate window. Run Check Hot Pixels again."
                    .into()
            }
            Self::Rejected { status, .. } => {
                format!("The camera rejected this baseline ({status}). No mask can be applied from it.")
            }
            Self::Blocked { reason, .. } => {
                format!("The completed baseline is not usable for a mask: {reason}")
            }
            Self::NoCandidates => {
                let median_multiplier = match snapshot
                    .hot_pixel
                    .latest_report
                    .as_ref()
                    .map(hot_pixel_profile_for_report)
                {
                    Some(Ok(profile)) => profile.detection.median_multiplier.to_string(),
                    Some(Err(error)) => {
                        eprintln!("hot-pixel baseline profile is unavailable: {error}");
                        "the active".to_owned()
                    }
                    None => "the active".to_owned(),
                };
                format!(
                    "No pixel exceeded {median_multiplier} × the median in this window. There are no slots to apply."
                )
            }
            Self::Selectable => return None,
        };
        Some(reason)
    }
}

pub(super) fn hot_pixel_profile_for_report(
    report: &HotPixelBaselineReport,
) -> Result<HotPixelProfile, String> {
    match report.profile {
        HotPixelProfileState::Active(profile) => {
            profile
                .mask
                .validate()
                .map_err(|error| format!("hot-pixel mask profile is invalid: {error}"))?;
            profile
                .detection
                .validate()
                .map_err(|error| format!("hot-pixel detection profile is invalid: {error}"))?;
            if profile.mask.sensor_width != report.sensor_width
                || profile.mask.sensor_height != report.sensor_height
            {
                return Err(format!(
                    "the report geometry {} × {} does not match its mask profile {} × {}",
                    report.sensor_width,
                    report.sensor_height,
                    profile.mask.sensor_width,
                    profile.mask.sensor_height
                ));
            }
            if report.pixel_mask.len() != profile.mask.word_count {
                return Err(format!(
                    "the report carries {} mask words. The active profile requires {}",
                    report.pixel_mask.len(),
                    profile.mask.word_count
                ));
            }
            Ok(profile)
        }
        HotPixelProfileState::Legacy => Err(
            "the report carries legacy profile data without a pixel-mask profile. This build will not infer sensor geometry.".into(),
        ),
        HotPixelProfileState::Unsupported { mask, .. } => Err(format!(
            "this camera reports that pixel masks are unsupported ({} × {} geometry reported)",
            mask.sensor_width, mask.sensor_height
        )),
    }
}

pub(super) fn hot_pixel_profile_for_snapshot(
    snapshot: &Snapshot,
) -> Result<HotPixelProfile, String> {
    if let Some(report) = snapshot.hot_pixel.latest_report.as_ref() {
        return hot_pixel_profile_for_report(report);
    }
    hot_pixel_capability_profile(snapshot)
}

pub(super) fn hot_pixel_capability_profile(snapshot: &Snapshot) -> Result<HotPixelProfile, String> {
    let Some(capabilities) = snapshot.device_capabilities.as_ref() else {
        return Err(
            "camera descriptors with a hot-pixel profile are unavailable. Geometry cannot be inferred"
                .into(),
        );
    };
    match capabilities.hot_pixel_profile {
        HotPixelProfileState::Active(profile) => {
            profile
                .mask
                .validate()
                .map_err(|error| format!("hot-pixel mask profile is invalid: {error}"))?;
            profile
                .detection
                .validate()
                .map_err(|error| format!("hot-pixel detection profile is invalid: {error}"))?;
            Ok(profile)
        }
        HotPixelProfileState::Legacy => Err(
            "the camera did not report a hot-pixel mask profile. Legacy descriptors cannot be used to infer a sensor.".into(),
        ),
        HotPixelProfileState::Unsupported { mask, .. } => Err(format!(
            "this camera reports that pixel masks are unsupported ({} × {} geometry reported)",
            mask.sensor_width, mask.sensor_height
        )),
    }
}

pub(super) fn hot_pixel_selection_limit(profile: HotPixelProfile) -> usize {
    profile.mask.maximum_entries
}

fn hot_pixel_encoding_copy(profile: PixelMaskProfile) -> String {
    match profile.encoding {
        PixelMaskEncoding::RowMajorCode { index_offset } => format!(
            "row-major code (x + y × {} + {index_offset})",
            profile.sensor_width
        ),
        PixelMaskEncoding::PackedCoordinateList => "packed coordinate list".into(),
        PixelMaskEncoding::Bitmap => "bitmap".into(),
        PixelMaskEncoding::Unsupported => "unsupported".into(),
    }
}

pub(super) fn hot_pixel_profile_summary(profile: HotPixelProfile) -> String {
    format!(
        "{} × {} sensor. {}-entry {}-word mask. {} bits per code. {}. {} × median threshold. {} baseline window.",
        profile.mask.sensor_width,
        profile.mask.sensor_height,
        profile.mask.maximum_entries,
        profile.mask.word_count,
        profile.mask.code_bits,
        hot_pixel_encoding_copy(profile.mask),
        profile.detection.median_multiplier,
        ui_design::format_duration(Some(ui_design::DurationInput::Time(
            profile.detection.baseline_window
        )))
    )
}

pub(super) fn hot_pixel_assessment_copy(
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

pub(super) fn hot_pixel_report_assessment(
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
        Err(reason) => {
            return HotPixelReportAssessment::Blocked {
                reason,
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
            ui_design::format_rate_hz(Some(report.median_rate_hz)),
            ui_design::format_count(
                Some(report.sampled_event_count),
                ui_design::CountUnit::Events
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
    let candidate_limit_u32 = match u32::try_from(profile.detection.candidate_limit) {
        Ok(limit) => limit,
        Err(_) => u32::MAX,
    };
    if report.overflow_count > candidate_limit_u32 {
        let qualifying = u64::from(report.candidate_count) + u64::from(report.overflow_count);
        return Some(format!(
            "The baseline flagged {} pixels, with {} beyond the {} candidate slots in the detection profile. That candidate flood is consistent with scene activity or a degenerate median, not a reviewable defect list.",
            ui_design::format_count(Some(qualifying), ui_design::CountUnit::None),
            ui_design::format_count(
                Some(u64::from(report.overflow_count)),
                ui_design::CountUnit::None
            ),
            profile.detection.candidate_limit
        ));
    }
    None
}

pub(super) fn hot_pixel_start_reason(snapshot: &Snapshot) -> Option<String> {
    if snapshot.hot_pixel.is_running() {
        return None;
    }
    if snapshot.source != Some(crate::capture_protocol::Source::Camera) {
        return Some(match snapshot.source {
            Some(crate::capture_protocol::Source::Replay) => {
                "Hot-pixel checks need a live camera, not a replay.".into()
            }
            Some(crate::capture_protocol::Source::Synthetic) => {
                "Hot-pixel checks need a live camera, not a synthetic preview.".into()
            }
            Some(crate::capture_protocol::Source::Camera) | None => {
                "Start a camera preview before checking hot pixels.".into()
            }
        });
    }
    if snapshot.phase == Phase::Error {
        return Some("The camera session failed. Start a new preview.".into());
    }
    if !snapshot.camera_ready || snapshot.phase == Phase::Starting {
        return Some("Waiting for the camera to finish connecting.".into());
    }
    if snapshot.phase != Phase::Running {
        return Some("Start a camera preview before checking hot pixels.".into());
    }
    if let Err(reason) = hot_pixel_capability_profile(snapshot) {
        return Some(reason);
    }
    if snapshot.pending_camera_reopen {
        return Some("Wait for the camera reconnect before starting a baseline.".into());
    }
    if snapshot.pending_configuration_request.is_some() {
        return Some(
            "Wait for the pending camera configuration request before starting a baseline. The sensor must stay fixed while measuring."
                .into(),
        );
    }
    match super::model::recording_phase_for_writes(snapshot) {
        Some(wire::RecordingPhase::Idle) => None,
        Some(wire::RecordingPhase::Starting) => {
            Some("Wait for recording to start or be rejected before checking hot pixels.".into())
        }
        Some(wire::RecordingPhase::Recording) => {
            Some("Stop recording before checking hot pixels. A baseline must run while recording is idle.".into())
        }
        Some(wire::RecordingPhase::Flushing) => {
            Some("Wait for the recording to finish saving before checking hot pixels.".into())
        }
        Some(wire::RecordingPhase::Completed) => {
            Some("Start a new preview before checking hot pixels.".into())
        }
        Some(wire::RecordingPhase::Failed) => {
            Some("Start a new preview after the recording error before checking hot pixels.".into())
        }
        None => Some("Wait for recording to be confirmed idle before checking hot pixels.".into()),
    }
}

pub(super) fn hot_pixel_cancellation_copy(cancellation: HotPixelBaselineCancellation) -> String {
    let reason = match cancellation.reason {
        HotPixelBaselineCancellationReason::CameraReopen => "the camera reopened",
        HotPixelBaselineCancellationReason::SessionGenerationChanged => {
            "the camera session generation changed"
        }
        HotPixelBaselineCancellationReason::SourceNotReady => {
            "the camera source stopped being ready"
        }
        HotPixelBaselineCancellationReason::CalibratedRecordingStopped => {
            "Calibrate and Record stopped"
        }
        HotPixelBaselineCancellationReason::WorkerReported => {
            "the camera worker cancelled the baseline"
        }
    };
    format!(
        "Baseline generation {} was cancelled because {reason}. No sensor setting changed. Run Check Hot Pixels again once the camera is ready.",
        cancellation.generation
    )
}

pub(super) fn hot_pixel_apply_reason(
    snapshot: &Snapshot,
    controller: &DeviceControlsController,
    review: HotPixelReview,
    selection: &BTreeSet<(u16, u16)>,
    assessment: &HotPixelReportAssessment,
) -> Option<String> {
    if let Some(reason) = assessment.non_selectable_reason(snapshot) {
        return Some(reason);
    }
    if selection.is_empty() {
        return Some(
            "Select at least one candidate pixel. No slots are selected by default.".into(),
        );
    }
    if !review.is_confirmed() {
        return Some(
            "Confirm that you reviewed the selected slots and verified the active slot convention with a known pixel."
                .into(),
        );
    }
    if !writes_allowed(snapshot) {
        return Some(match sensor_write_lock_reason(snapshot) {
            Some(reason) => reason,
            None => "Sensor writes require a ready camera with recording confirmed idle.".into(),
        });
    }
    if snapshot.pending_camera_reopen {
        return Some("Wait for the pending camera reconnect before applying a mask.".into());
    }
    if controller.pending_for_ui(snapshot).is_some() {
        return Some("Wait for the outstanding camera configuration request to finish.".into());
    }
    if controller.submitted_request().is_some() && !controller.may_submit_after_result(snapshot) {
        return Some(
            "A matching camera driver-call return is required before submitting another request."
                .into(),
        );
    }
    let Some(draft) = controller.configuration() else {
        return Some("Wait for the camera's current configuration before applying a mask.".into());
    };
    let Some(acknowledged) = controller
        .applied()
        .or(snapshot.acknowledged_configuration.as_ref())
    else {
        return Some("Wait for the camera's current configuration to be acknowledged.".into());
    };
    let mut comparison = draft.clone();
    comparison.pixel_mask = acknowledged.pixel_mask.clone();
    if comparison != *acknowledged {
        return Some(
            "Apply or revert other staged sensor changes before applying a hot-pixel mask. This apply submits the complete configuration."
                .into(),
        );
    }
    let Some(capabilities) = snapshot.device_capabilities.as_ref() else {
        return Some("Camera descriptors are unavailable for a pixel-mask update.".into());
    };
    let Some(descriptor) = capabilities
        .attributes
        .iter()
        .find(|attribute| attribute.id == wire::AttributeId::PixelMask)
    else {
        return Some("This camera does not describe a writable pixel mask.".into());
    };
    if !super::model::descriptor_live_writable(descriptor) {
        return Some("The pixel mask is not live-writable for this camera.".into());
    }
    None
}

pub(super) fn hot_pixel_mask_words(
    candidates: &[&HotPixelCandidateReport],
    profile: HotPixelProfile,
) -> Result<Vec<u64>, String> {
    profile
        .mask
        .validate()
        .map_err(|error| format!("hot-pixel mask profile is invalid: {error}"))?;
    if candidates.is_empty() {
        return Err("Select at least one candidate pixel.".into());
    }
    let limit = hot_pixel_selection_limit(profile);
    if candidates.len() > limit {
        return Err(format!(
            "The {}-slot mask cannot hold {} selected pixels.",
            limit,
            candidates.len()
        ));
    }
    let mut words = vec![0_u64; profile.mask.word_count];
    let mut seen = BTreeSet::new();
    for (slot, candidate) in candidates.iter().enumerate() {
        if !seen.insert((candidate.x, candidate.y)) {
            return Err(format!(
                "Candidate ({}, {}) is selected more than once.",
                candidate.x, candidate.y
            ));
        }
        profile
            .mask
            .place_pixel(&mut words, slot, candidate.x, candidate.y)
            .map_err(|error| {
                format!(
                    "Candidate ({}, {}) cannot be packed into the {} × {} mask profile: {error}",
                    candidate.x, candidate.y, profile.mask.sensor_width, profile.mask.sensor_height
                )
            })?;
    }
    Ok(words)
}

pub(super) fn hot_pixel_dominant_share(report: &HotPixelBaselineReport) -> Option<f64> {
    let dominant = report.candidates.first()?;
    if report.sampled_event_count == 0 {
        return None;
    }
    Some(dominant.event_count as f64 / report.sampled_event_count as f64)
}

pub(super) fn hot_pixel_summary_text(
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
        HotPixelProfileState::Active(profile) => hot_pixel_profile_summary(profile),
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
            ui_design::format_duration(Some(ui_design::DurationInput::Microseconds(u128::from(
                report.window_duration_us
            )))),
            ui_design::format_count(Some(report.sampled_event_count), ui_design::CountUnit::None)
        ),
        format!(
            "Median pixel rate: {}. Threshold ({median_multiplier} median): {}",
            ui_design::format_rate_hz(Some(report.median_rate_hz)),
            ui_design::format_rate_hz(Some(report.threshold_rate_hz))
        ),
        format!(
            "Candidates captured: {}. Beyond {candidate_limit} candidate slots: {}",
            ui_design::format_count(
                Some(u64::from(report.candidate_count)),
                ui_design::CountUnit::None
            ),
            ui_design::format_count(
                Some(u64::from(report.overflow_count)),
                ui_design::CountUnit::None
            )
        ),
    ];
    if let Some(dominant) = report.candidates.first() {
        let share = match hot_pixel_dominant_share(report) {
            Some(share) => share,
            None => 0.0,
        } * 100.0;
        let multiple = if report.median_rate_hz > 0.0 {
            dominant.rate_hz / report.median_rate_hz
        } else {
            0.0
        };
        lines.push(format!(
            "Dominant pixel: ({}, {}), {}, {}, {:.1} × median, {:.3}% of sampled events",
            dominant.x,
            dominant.y,
            ui_design::format_count(Some(dominant.event_count), ui_design::CountUnit::Events),
            ui_design::format_rate_hz(Some(dominant.rate_hz)),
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

pub(super) fn hot_pixel_calibration_status_copy(status: HotPixelCalibrationStatus) -> String {
    match status {
        HotPixelCalibrationStatus::Unavailable(reason) => {
            let detail = match reason {
                HotPixelCalibrationUnavailableReason::NoBaseline => {
                    "no baseline has run in this camera session"
                }
            };
            format!("Unavailable: {detail}.")
        }
        HotPixelCalibrationStatus::AwaitingVerification => {
            "Awaiting post-mask verification for the applied mask.".into()
        }
        HotPixelCalibrationStatus::Current => {
            "Current: post-mask verification matches the active camera session and applied mask."
                .into()
        }
        HotPixelCalibrationStatus::Invalidated(reason) => {
            let detail = match reason {
                HotPixelCalibrationInvalidationReason::ConfigurationApplySubmitted => {
                    "a camera configuration apply was submitted"
                }
                HotPixelCalibrationInvalidationReason::CameraReopenSubmitted => {
                    "a camera reopen was submitted"
                }
                HotPixelCalibrationInvalidationReason::CameraReopened => {
                    "the camera session reopened"
                }
                HotPixelCalibrationInvalidationReason::MaskChanged => "the pixel mask changed",
                HotPixelCalibrationInvalidationReason::SessionGenerationChanged => {
                    "the camera session generation changed"
                }
                HotPixelCalibrationInvalidationReason::ConfigurationRejected => {
                    "the configuration request was rejected"
                }
            };
            format!(
                "Invalidated: {detail}. Run a baseline, apply the reviewed mask and verify it again."
            )
        }
    }
}

pub(super) fn calibrated_recording_selection_copy(selection: &HotPixelMaskSelection) -> String {
    match selection {
        HotPixelMaskSelection::Dominant => "dominant ranked pixel".into(),
        HotPixelMaskSelection::Detected => "all detected candidates".into(),
        HotPixelMaskSelection::Selected(selection) => {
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

pub(super) fn calibrated_recording_copy(state: &CalibratedRecordingState) -> String {
    match state.stage() {
        CalibratedRecordingStage::Idle => {
            "Calibrate and Record is not running. The manual Check Hot Pixels and Apply Selected Mask controls stay independent.".into()
        }
        CalibratedRecordingStage::Baseline
        | CalibratedRecordingStage::Apply
        | CalibratedRecordingStage::Reopen
        | CalibratedRecordingStage::Verification
        | CalibratedRecordingStage::RecordingStart => state.plan().map_or_else(
            || format!("Calibrate and Record: {} in progress.", state.stage().label()),
            |plan| {
                format!(
                    "Calibrate and Record: {} in progress. Destination: {}. Selection: {}. Recording starts only after post-mask verification for the reopened session and applied mask.",
                    state.stage().label(),
                    plan.destination,
                    calibrated_recording_selection_copy(&plan.selection)
                )
            },
        ),
        CalibratedRecordingStage::Completed => state.plan().map_or_else(
            || "Calibrate and Record completed without a preserved plan.".into(),
            |plan| {
                if plan.start_recording {
                    format!(
                        "Recording start submitted for {} with the preserved context and applied mask. Post-mask verification is current for the reopened camera session.",
                        plan.destination
                    )
                } else {
                    "Hot-pixel calibration completed: mask applied, camera reopened and verified. Recording was not started.".into()
                }
            },
        ),
        CalibratedRecordingStage::Failed => state
            .failure()
            .map_or_else(
                || "Calibrate and Record stopped without a failure reason.".into(),
                |failure| failure.copy(),
            ),
        CalibratedRecordingStage::Cancelled => state
            .cancellation()
            .map_or_else(
                || "Calibrate and Record was cancelled before recording started.".into(),
                |cancellation| cancellation.copy(),
            ),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum HotPixelReview {
    #[default]
    Pending,
    Confirmed,
}

impl HotPixelReview {
    pub(super) fn is_confirmed(self) -> bool {
        matches!(self, Self::Confirmed)
    }

    pub(super) fn reset(&mut self) {
        *self = Self::Pending;
    }

    pub(super) fn toggle(&mut self) {
        *self = if self.is_confirmed() {
            Self::Pending
        } else {
            Self::Confirmed
        };
    }
}

pub(super) enum HotPixelSyncAction {
    None,
    CancelSourceNotReady,
    StopForBusyRecording,
}

pub(super) struct HotPixelSyncOutcome {
    pub(super) action: HotPixelSyncAction,
    pub(super) observed_cancellation: Option<HotPixelBaselineCancellation>,
}

pub(super) struct HotPixelBaselineWorkflow {
    pub(super) selection: BTreeSet<(u16, u16)>,
    pub(super) selection_generation: u64,
    pub(super) review: HotPixelReview,
    pub(super) observed_cancellation_generation: Option<u64>,
    pub(super) profile: Option<HotPixelProfile>,
    pub(super) calibrated_message: String,
    pub(super) message: String,
}

impl Default for HotPixelBaselineWorkflow {
    fn default() -> Self {
        Self {
            selection: BTreeSet::new(),
            selection_generation: 0,
            review: HotPixelReview::Pending,
            observed_cancellation_generation: None,
            profile: None,
            calibrated_message: calibrated_recording_copy(&CalibratedRecordingState::default()),
            message: "No hot-pixel baseline has run in this session. No mask slots are selected by default.".into(),
        }
    }
}

pub(super) struct PreparedHotPixelMask {
    pub(super) application: HotPixelMaskApplication,
    pub(super) draft: DeviceSensorConfiguration,
    pub(super) original: DeviceSensorConfiguration,
    pub(super) selected_count: usize,
}

impl HotPixelBaselineWorkflow {
    fn selected_candidates<'a>(
        &self,
        report: &'a HotPixelBaselineReport,
    ) -> Vec<&'a HotPixelCandidateReport> {
        report
            .candidates
            .iter()
            .filter(|candidate| self.selection.contains(&(candidate.x, candidate.y)))
            .collect()
    }

    pub(super) fn toggle_candidate(&mut self, x: u16, y: u16) {
        let limit = self.profile.map_or(0, hot_pixel_selection_limit);
        if !self.selection.remove(&(x, y)) && self.selection.len() < limit {
            self.selection.insert((x, y));
        }
        self.review.reset();
    }

    pub(super) fn clear_selection(&mut self) {
        self.selection.clear();
        self.review.reset();
        self.message = "Cleared all hot-pixel slot selections.".into();
    }

    pub(super) fn observe_calibrated_recording(&mut self, state: &CalibratedRecordingState) {
        let copy = calibrated_recording_copy(state);
        if self.calibrated_message != copy {
            self.calibrated_message = copy;
        }
    }

    pub(super) fn synchronize(&mut self, snapshot: &Snapshot) -> HotPixelSyncOutcome {
        self.profile = match hot_pixel_capability_profile(snapshot) {
            Ok(profile) => Some(profile),
            Err(capability_error) => match snapshot
                .hot_pixel
                .latest_report
                .as_ref()
                .map(hot_pixel_profile_for_report)
            {
                Some(Ok(profile)) => Some(profile),
                Some(Err(report_error)) => {
                    eprintln!(
                        "hot-pixel profile is unavailable from camera capabilities ({capability_error}) and baseline report ({report_error})"
                    );
                    None
                }
                None => {
                    eprintln!(
                        "hot-pixel profile is unavailable from camera capabilities: {capability_error}"
                    );
                    None
                }
            },
        };
        let report_generation = match snapshot
            .hot_pixel
            .latest_report
            .as_ref()
            .map(|report| report.generation)
        {
            Some(generation) => generation,
            None => 0,
        };
        if report_generation != self.selection_generation {
            self.selection_generation = report_generation;
            self.selection.clear();
            self.review.reset();
        }
        let mut observed_cancellation = None;
        if let Some(cancellation) = snapshot.hot_pixel.cancellation()
            && self.observed_cancellation_generation != Some(cancellation.generation)
        {
            self.observed_cancellation_generation = Some(cancellation.generation);
            self.message = hot_pixel_cancellation_copy(cancellation);
            observed_cancellation = Some(cancellation);
        }
        if snapshot.hot_pixel.awaiting_generation().is_none() {
            return HotPixelSyncOutcome {
                action: HotPixelSyncAction::None,
                observed_cancellation,
            };
        }
        if snapshot.source != Some(crate::capture_protocol::Source::Camera)
            || snapshot.phase != Phase::Running
            || !snapshot.camera_ready
        {
            return HotPixelSyncOutcome {
                action: HotPixelSyncAction::CancelSourceNotReady,
                observed_cancellation,
            };
        }
        if !hot_pixel_idle(snapshot) && !snapshot.hot_pixel.stop_requested() {
            return HotPixelSyncOutcome {
                action: HotPixelSyncAction::StopForBusyRecording,
                observed_cancellation,
            };
        }
        HotPixelSyncOutcome {
            action: HotPixelSyncAction::None,
            observed_cancellation,
        }
    }

    pub(super) fn prepare_mask_application(
        &self,
        controller: &DeviceControlsController,
        snapshot: &Snapshot,
    ) -> Result<PreparedHotPixelMask, String> {
        let report = snapshot
            .hot_pixel
            .latest_report
            .as_ref()
            .ok_or_else(|| "Run Check Hot Pixels before applying a mask.".to_string())?;
        let assessment =
            hot_pixel_report_assessment(Some(report), snapshot.hot_pixel.requested_generation());
        if let Some(reason) = hot_pixel_apply_reason(
            snapshot,
            controller,
            self.review,
            &self.selection,
            &assessment,
        ) {
            return Err(reason);
        }
        let profile = hot_pixel_profile_for_report(report)?;
        let selected = self.selected_candidates(report);
        let words = hot_pixel_mask_words(&selected, profile)?;
        if words.len() != profile.mask.word_count {
            return Err(format!(
                "The hot-pixel mask must contain exactly {} words. Packed {}.",
                profile.mask.word_count,
                words.len()
            ));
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
            .ok_or_else(|| "Camera configuration is not available.".to_string())?;
        let mut draft = original.clone();
        draft.pixel_mask = words;
        crate::capture_protocol::configuration::validate_sensor_configuration(&draft, None)
            .map_err(|error| error.to_string())?;
        Ok(PreparedHotPixelMask {
            application,
            draft,
            original,
            selected_count: selected.len(),
        })
    }
}
