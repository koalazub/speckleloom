use std::collections::BTreeMap;

use crate::diagnostic_category::DiagnosticCategory;
use capture_protocol_core::wire;
use native_camera::{
    HotPixelBaselineReport as NativeHotPixelReport, HotPixelBaselineStatus as NativeHotPixelStatus,
    HotPixelCandidate, HotPixelDetector,
};
use native_stream_types::{
    HotPixelDetectionProfile, HotPixelProfile, NativeBatch, PixelMaskEncoding, PixelMaskProfile,
    PixelMaskSupport, SensorGeometry,
};

use super::output::{OutputBus, publish_error};

pub(super) const HOT_PIXEL_EVIDENCE_CANDIDATES: usize = 4;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct HotPixelBaselineEvidence {
    pub(super) status: NativeHotPixelStatus,
    pub(super) generation: u64,
    pub(super) mask_profile: PixelMaskProfile,
    pub(super) detection_profile: HotPixelDetectionProfile,
    pub(super) sensor_width: u32,
    pub(super) sensor_height: u32,
    pub(super) window_duration_us: u64,
    pub(super) sampled_event_count: u64,
    pub(super) median_rate_hz: f64,
    pub(super) threshold_rate_hz: f64,
    pub(super) candidate_count: u32,
    pub(super) overflow_count: u32,
    pub(super) pixel_mask: Vec<u64>,
    pub(super) candidates: [HotPixelCandidate; HOT_PIXEL_EVIDENCE_CANDIDATES],
    pub(super) candidate_summary_count: usize,
}

impl HotPixelBaselineEvidence {
    pub(super) fn from_report(report: &NativeHotPixelReport) -> Option<Self> {
        if report.status != NativeHotPixelStatus::Completed
            || report.mask_profile.support() != PixelMaskSupport::Supported
            || report.mask_profile.validate().is_err()
            || report.detection_profile.validate().is_err()
            || report.pixel_mask.len() != report.mask_profile.word_count
        {
            return None;
        }
        let mut candidates = [HotPixelCandidate {
            x: 0,
            y: 0,
            event_count: 0,
            rate_hz: 0.0,
        }; HOT_PIXEL_EVIDENCE_CANDIDATES];
        let candidate_summary_count = report.candidates.len().min(HOT_PIXEL_EVIDENCE_CANDIDATES);
        candidates[..candidate_summary_count]
            .copy_from_slice(&report.candidates[..candidate_summary_count]);
        Some(Self {
            status: report.status,
            generation: report.generation,
            mask_profile: report.mask_profile,
            detection_profile: report.detection_profile,
            sensor_width: report.sensor_width,
            sensor_height: report.sensor_height,
            window_duration_us: report.window_duration_us,
            sampled_event_count: report.sampled_event_count,
            median_rate_hz: report.median_rate_hz,
            threshold_rate_hz: report.threshold_rate_hz,
            candidate_count: report.candidate_count,
            overflow_count: report.overflow_count,
            pixel_mask: report.pixel_mask.clone(),
            candidates,
            candidate_summary_count,
        })
    }
}

fn hot_pixel_mask_words_text(mask: &[u64]) -> String {
    mask.iter()
        .map(|word| format!("{word:016x}"))
        .collect::<Vec<_>>()
        .join(",")
}

fn hot_pixel_candidate_summary_text(evidence: &HotPixelBaselineEvidence) -> String {
    if evidence.candidate_summary_count == 0 {
        return "none".to_owned();
    }
    evidence.candidates[..evidence.candidate_summary_count]
        .iter()
        .enumerate()
        .map(|(index, candidate)| {
            format!(
                "{},{},{},{},{:.6}",
                index + 1,
                candidate.x,
                candidate.y,
                candidate.event_count,
                candidate.rate_hz
            )
        })
        .collect::<Vec<_>>()
        .join(";")
}

#[derive(Clone, Copy)]
pub(super) enum HotPixelRecordingEvidence<'a> {
    Available(&'a HotPixelBaselineEvidence),
    Unavailable(&'static str),
}

pub(super) struct HotPixelEvidenceState {
    pub(super) evidence: Option<HotPixelBaselineEvidence>,
    pub(super) unavailable_reason: &'static str,
}

impl HotPixelEvidenceState {
    pub(super) fn new() -> Self {
        Self {
            evidence: None,
            unavailable_reason: "no_completed_baseline",
        }
    }

    pub(super) fn recording_evidence(&self) -> HotPixelRecordingEvidence<'_> {
        match &self.evidence {
            Some(evidence) => HotPixelRecordingEvidence::Available(evidence),
            None => HotPixelRecordingEvidence::Unavailable(self.unavailable_reason),
        }
    }

    pub(super) fn record(&mut self, evidence: HotPixelBaselineEvidence) {
        self.evidence = Some(evidence);
    }

    fn invalidate(&mut self, reason: &'static str) {
        self.evidence = None;
        self.unavailable_reason = reason;
    }

    pub(super) fn invalidate_for_mask_apply(&mut self) {
        self.invalidate("invalidated_by_mask_apply");
    }

    pub(super) fn invalidate_for_camera_reopen(&mut self) {
        self.invalidate("invalidated_by_camera_reopen");
    }
}

fn wire_hot_pixel_status(status: NativeHotPixelStatus) -> wire::HotPixelBaselineStatus {
    match status {
        NativeHotPixelStatus::Idle => wire::HotPixelBaselineStatus::Idle,
        NativeHotPixelStatus::Running => wire::HotPixelBaselineStatus::Running,
        NativeHotPixelStatus::Completed => wire::HotPixelBaselineStatus::Completed,
        NativeHotPixelStatus::Cancelled => wire::HotPixelBaselineStatus::Cancelled,
        NativeHotPixelStatus::RejectedStaleGeneration => {
            wire::HotPixelBaselineStatus::RejectedStaleGeneration
        }
        NativeHotPixelStatus::RejectedAlreadyRunning => {
            wire::HotPixelBaselineStatus::RejectedAlreadyRunning
        }
        NativeHotPixelStatus::RejectedUnknownGeneration => {
            wire::HotPixelBaselineStatus::RejectedUnknownGeneration
        }
        NativeHotPixelStatus::RejectedNotIdle => wire::HotPixelBaselineStatus::RejectedNotIdle,
        NativeHotPixelStatus::RejectedGeometry => wire::HotPixelBaselineStatus::RejectedGeometry,
    }
}

pub(super) fn hot_pixel_baseline_metadata(
    source: HotPixelRecordingEvidence<'_>,
) -> BTreeMap<String, String> {
    let unavailable = || "unavailable".to_owned();
    let evidence = match source {
        HotPixelRecordingEvidence::Available(evidence) => Some(evidence),
        HotPixelRecordingEvidence::Unavailable(_) => None,
    };
    let (status, missing_reason) = match source {
        HotPixelRecordingEvidence::Available(evidence) => (
            wire_hot_pixel_status(evidence.status)
                .metadata_name()
                .to_owned(),
            "not_applicable",
        ),
        HotPixelRecordingEvidence::Unavailable(reason) => ("unavailable".to_owned(), reason),
    };
    BTreeMap::from([
        ("hot_pixel_baseline_status".to_owned(), status),
        (
            "hot_pixel_baseline_missing_reason".to_owned(),
            missing_reason.to_owned(),
        ),
        (
            "hot_pixel_baseline_generation".to_owned(),
            evidence.map_or_else(unavailable, |evidence| evidence.generation.to_string()),
        ),
        (
            "hot_pixel_baseline_sensor_width".to_owned(),
            evidence.map_or_else(unavailable, |evidence| evidence.sensor_width.to_string()),
        ),
        (
            "hot_pixel_baseline_sensor_height".to_owned(),
            evidence.map_or_else(unavailable, |evidence| evidence.sensor_height.to_string()),
        ),
        (
            "hot_pixel_baseline_window_us".to_owned(),
            evidence.map_or_else(unavailable, |evidence| {
                evidence.window_duration_us.to_string()
            }),
        ),
        (
            "hot_pixel_baseline_sampled_events".to_owned(),
            evidence.map_or_else(unavailable, |evidence| {
                evidence.sampled_event_count.to_string()
            }),
        ),
        (
            "hot_pixel_baseline_median_rate_hz".to_owned(),
            evidence.map_or_else(unavailable, |evidence| {
                format!("{:.6}", evidence.median_rate_hz)
            }),
        ),
        (
            "hot_pixel_baseline_threshold_rate_hz".to_owned(),
            evidence.map_or_else(unavailable, |evidence| {
                format!("{:.6}", evidence.threshold_rate_hz)
            }),
        ),
        (
            "hot_pixel_baseline_candidate_count".to_owned(),
            evidence.map_or_else(unavailable, |evidence| evidence.candidate_count.to_string()),
        ),
        (
            "hot_pixel_baseline_overflow_count".to_owned(),
            evidence.map_or_else(unavailable, |evidence| evidence.overflow_count.to_string()),
        ),
        (
            "hot_pixel_baseline_mask_profile".to_owned(),
            evidence.map_or_else(unavailable, |evidence| {
                let mask = evidence.mask_profile;
                let index_offset = match mask.encoding {
                    PixelMaskEncoding::RowMajorCode { index_offset } => index_offset,
                    PixelMaskEncoding::PackedCoordinateList
                    | PixelMaskEncoding::Bitmap
                    | PixelMaskEncoding::Unsupported => 0,
                };
                format!(
                    "support={},width={},height={},maximum_entries={},code_bits={},word_count={},word_bits={},encoding={},index_offset={index_offset}",
                    match mask.support() {
                        PixelMaskSupport::Supported => "supported",
                        PixelMaskSupport::Unsupported => "unsupported",
                    },
                    mask.sensor_width,
                    mask.sensor_height,
                    mask.maximum_entries,
                    mask.code_bits,
                    mask.word_count,
                    mask.word_bits,
                    mask.encoding.name()
                )
            }),
        ),
        (
            "hot_pixel_baseline_detection_profile".to_owned(),
            evidence.map_or_else(unavailable, |evidence| {
                let detection = evidence.detection_profile;
                format!(
                    "median_multiplier={},minimum_events={},candidate_limit={},baseline_window_us={}",
                    detection.median_multiplier,
                    detection.minimum_events,
                    detection.candidate_limit,
                    detection.baseline_window.as_micros()
                )
            }),
        ),
        (
            "hot_pixel_baseline_mask_words".to_owned(),
            evidence.map_or_else(unavailable, |evidence| {
                hot_pixel_mask_words_text(&evidence.pixel_mask)
            }),
        ),
        (
            "hot_pixel_baseline_top_candidates".to_owned(),
            evidence.map_or_else(unavailable, hot_pixel_candidate_summary_text),
        ),
    ])
}

pub(super) fn hot_pixel_report_packet(report: &NativeHotPixelReport) -> Result<Vec<u8>, String> {
    let status = wire_hot_pixel_status(report.status);
    let candidates = report
        .candidates
        .iter()
        .map(|candidate| capture_protocol_core::HotPixelCandidateReport {
            x: candidate.x,
            y: candidate.y,
            event_count: candidate.event_count,
            rate_hz: candidate.rate_hz,
        })
        .collect();
    let profile = if report.mask_profile.support() == PixelMaskSupport::Supported {
        capture_protocol_core::HotPixelProfileState::Active(HotPixelProfile {
            mask: report.mask_profile,
            detection: report.detection_profile,
        })
    } else {
        capture_protocol_core::HotPixelProfileState::Unsupported {
            mask: report.mask_profile,
            detection: report.detection_profile,
        }
    };
    capture_protocol_core::encode_hot_pixel_baseline_report(
        &capture_protocol_core::HotPixelBaselineReport {
            status,
            generation: report.generation,
            sensor_width: report.sensor_width,
            sensor_height: report.sensor_height,
            start_sensor_time_us: report.start_sensor_time_us,
            end_sensor_time_us: report.end_sensor_time_us,
            window_duration_us: report.window_duration_us,
            sampled_event_count: report.sampled_event_count,
            median_rate_hz: report.median_rate_hz,
            threshold_rate_hz: report.threshold_rate_hz,
            candidate_count: report.candidate_count,
            overflow_count: report.overflow_count,
            candidates,
            profile,
            pixel_mask: report.pixel_mask.clone(),
        },
    )
    .map_err(|error| format!("could not encode the hot-pixel baseline report: {error}"))
}

fn publish_hot_pixel_cancellation(
    detector: &mut HotPixelDetectorSlot,
    bus: &OutputBus,
) -> Result<Option<u64>, String> {
    let HotPixelDetectorSlot::Active(detector) = detector else {
        return Ok(None);
    };
    let Some(report) = detector.cancel() else {
        return Ok(None);
    };
    let generation = report.generation;
    bus.publish_critical(hot_pixel_report_packet(&report)?)?;
    Ok(Some(generation))
}

pub(super) fn rejected_hot_pixel_report(
    profile: capture_protocol_core::HotPixelProfileState,
    generation: u64,
    geometry: SensorGeometry,
    status: NativeHotPixelStatus,
) -> Option<NativeHotPixelReport> {
    let (mask_profile, detection_profile, word_count) = match profile {
        capture_protocol_core::HotPixelProfileState::Active(profile) => {
            (profile.mask, profile.detection, profile.mask.word_count)
        }
        capture_protocol_core::HotPixelProfileState::Unsupported { mask, detection } => {
            (mask, detection, 0)
        }
        capture_protocol_core::HotPixelProfileState::Legacy => return None,
    };
    Some(NativeHotPixelReport {
        status,
        generation,
        mask_profile,
        detection_profile,
        sensor_width: geometry.width(),
        sensor_height: geometry.height(),
        start_sensor_time_us: 0,
        end_sensor_time_us: 0,
        window_duration_us: 0,
        sampled_event_count: 0,
        median_rate_hz: 0.0,
        threshold_rate_hz: 0.0,
        candidate_count: 0,
        overflow_count: 0,
        candidates: Vec::new(),
        pixel_mask: vec![0; word_count],
    })
}

pub(super) enum HotPixelDetectorSlot {
    Inactive,
    Active(HotPixelDetector),
}

pub(super) struct HotPixelRuntime {
    detector: HotPixelDetectorSlot,
    profile: capture_protocol_core::HotPixelProfileState,
    pub(super) evidence: HotPixelEvidenceState,
}

impl HotPixelRuntime {
    pub(super) fn new(
        profile: capture_protocol_core::HotPixelProfileState,
    ) -> Result<Self, String> {
        let mut evidence = HotPixelEvidenceState::new();
        let detector = match profile.active() {
            Some(profile) => HotPixelDetectorSlot::Active(
                HotPixelDetector::new(profile).map_err(|error| error.to_string())?,
            ),
            None => {
                evidence.invalidate("unsupported_pixel_mask_profile");
                HotPixelDetectorSlot::Inactive
            }
        };
        Ok(Self {
            detector,
            profile,
            evidence,
        })
    }

    pub(super) fn observe(&mut self, batch: &NativeBatch) {
        if let HotPixelDetectorSlot::Active(detector) = &mut self.detector {
            detector.observe(batch);
        }
    }

    pub(super) fn invalidate_for_mask_apply(&mut self) {
        self.evidence.invalidate_for_mask_apply();
    }

    pub(super) fn invalidate_for_camera_reopen(&mut self) {
        self.evidence.invalidate_for_camera_reopen();
    }

    pub(super) fn recording_evidence(&self) -> HotPixelRecordingEvidence<'_> {
        self.evidence.recording_evidence()
    }

    pub(super) fn start_baseline(
        &mut self,
        recording_requested: bool,
        generation: u64,
        geometry: SensorGeometry,
        bus: &OutputBus,
    ) -> Result<(), String> {
        let report = if recording_requested {
            rejected_hot_pixel_report(
                self.profile,
                generation,
                geometry,
                NativeHotPixelStatus::RejectedNotIdle,
            )
        } else if let HotPixelDetectorSlot::Active(detector) = &mut self.detector {
            Some(detector.start_unanchored(generation))
        } else {
            rejected_hot_pixel_report(
                self.profile,
                generation,
                geometry,
                NativeHotPixelStatus::RejectedGeometry,
            )
        };
        match report {
            Some(report) => bus.publish_critical(hot_pixel_report_packet(&report)?),
            None => {
                publish_error(
                    bus,
                    DiagnosticCategory::HotPixelProfile,
                    "the worker has no pixel-mask profile for this camera; the hot-pixel baseline was not started",
                );
                Ok(())
            }
        }
    }

    pub(super) fn stop_baseline(
        &mut self,
        generation: u64,
        geometry: SensorGeometry,
        bus: &OutputBus,
    ) -> Result<(), String> {
        let report = match &mut self.detector {
            HotPixelDetectorSlot::Active(detector) => Some(detector.finish(generation)),
            HotPixelDetectorSlot::Inactive => rejected_hot_pixel_report(
                self.profile,
                generation,
                geometry,
                NativeHotPixelStatus::RejectedGeometry,
            ),
        };
        match report {
            Some(report) => {
                if let Some(evidence) = HotPixelBaselineEvidence::from_report(&report) {
                    self.evidence.record(evidence);
                }
                bus.publish_critical(hot_pixel_report_packet(&report)?)
            }
            None => {
                publish_error(
                    bus,
                    DiagnosticCategory::HotPixelProfile,
                    "the worker has no pixel-mask profile for this camera; the hot-pixel baseline could not be finalized",
                );
                Ok(())
            }
        }
    }

    pub(super) fn cancel(&mut self, bus: &OutputBus) -> Result<Option<u64>, String> {
        publish_hot_pixel_cancellation(&mut self.detector, bus)
    }
}
