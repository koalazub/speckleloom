mod accumulate;
mod classify;
mod markers;

use std::path::{Path, PathBuf};

use native_stream_types::{
    HotPixelDetectionProfileError, HotPixelProfile, PixelMaskProfileError, SensorGeometry,
};

use crate::raw_evt3::{Evt3DecodeError, RawEvt3ReadError, RawEvt3Recording};

pub use classify::{
    CalibrationCandidatePhase, CalibrationClassification, CalibrationPhaseSummary,
    CalibrationPixelCandidate, CalibrationThresholds, PixelMaskEntry, PixelMaskRecommendation,
};
pub use markers::{
    CALIBRATION_PHASE_COUNT_KEY, CALIBRATION_PHASE_KEY_PREFIX, CalibrationMarkerError,
    CalibrationPhase, CalibrationPhaseKind, CalibrationSchedule, MAX_CALIBRATION_PHASES,
    MAX_ILLUMINATION_LUX, MAX_LED_CURRENT_MA,
};

#[derive(Clone, Debug, PartialEq)]
pub struct CalibrationReport {
    pub profile: HotPixelProfile,
    pub container: PathBuf,
    pub container_sha256: String,
    pub container_bytes: u64,
    pub session_id: String,
    pub sensor_width: u32,
    pub sensor_height: u32,
    pub block_count: u64,
    pub event_count: u64,
    pub trigger_count: u64,
    pub suppressed_events: u64,
    pub resynchronisations: u64,
    pub events_outside_phases: u64,
    pub events_in_settle: u64,
    pub phases: Vec<CalibrationPhaseSummary>,
    pub thresholds: CalibrationThresholds,
    pub classification: CalibrationClassification,
    pub candidates: Vec<CalibrationPixelCandidate>,
    pub mask: PixelMaskRecommendation,
}

pub fn analyze_calibration_container(
    container: &Path,
    profile: HotPixelProfile,
) -> Result<CalibrationReport, CalibrationAnalysisError> {
    let recording = RawEvt3Recording::read(container)?;
    analyze_calibration_recording(&recording, profile)
}

pub fn analyze_calibration_recording(
    recording: &RawEvt3Recording,
    profile: HotPixelProfile,
) -> Result<CalibrationReport, CalibrationAnalysisError> {
    profile
        .mask
        .validate()
        .map_err(CalibrationProfileError::Mask)?;
    profile
        .detection
        .validate()
        .map_err(CalibrationProfileError::Detection)?;
    if profile.detection.candidate_limit > classify::MAX_CALIBRATION_CANDIDATES {
        return Err(CalibrationAnalysisError::CandidateLimitTooLarge {
            candidate_limit: profile.detection.candidate_limit,
            limit: classify::MAX_CALIBRATION_CANDIDATES,
        });
    }
    let schedule = CalibrationSchedule::from_manifest(&recording.manifest)?;
    let profile_geometry = profile
        .mask
        .sensor_geometry()
        .map_err(CalibrationProfileError::Mask)?;
    let Ok(width) = u16::try_from(profile_geometry.width()) else {
        return Err(CalibrationAnalysisError::GeometryNotRepresentable {
            width: profile_geometry.width(),
            height: profile_geometry.height(),
        });
    };
    let Ok(height) = u16::try_from(profile_geometry.height()) else {
        return Err(CalibrationAnalysisError::GeometryNotRepresentable {
            width: profile_geometry.width(),
            height: profile_geometry.height(),
        });
    };
    let geometry: SensorGeometry = recording.header.geometry.into();
    if geometry != profile_geometry {
        return Err(CalibrationAnalysisError::GeometryMismatch {
            container_width: geometry.width(),
            container_height: geometry.height(),
            profile_width: profile_geometry.width(),
            profile_height: profile_geometry.height(),
        });
    }
    let counts = accumulate::accumulate(recording, &schedule, width, height)?;
    let classified = classify::classify(&schedule, &counts, &profile, width, height)?;
    let candidates = classify::build_candidates(
        recording,
        &schedule,
        &counts,
        &classified,
        &profile,
        width,
        height,
    )?;
    let mask = classify::recommend_mask(profile.mask, &candidates)?;
    let decode = counts.decode;
    Ok(CalibrationReport {
        profile,
        container: recording.path.clone(),
        container_sha256: hex_bytes(&recording.source_sha256),
        container_bytes: recording.file_bytes,
        session_id: hex_bytes(&recording.header.session_id),
        sensor_width: profile.mask.sensor_width,
        sensor_height: profile.mask.sensor_height,
        block_count: decode.block_count,
        event_count: decode.event_count,
        trigger_count: decode.trigger_count,
        suppressed_events: decode.suppressed_events,
        resynchronisations: decode.resynchronisations,
        events_outside_phases: decode.events_outside_phases,
        events_in_settle: decode.events_in_settle,
        phases: classified.summaries,
        thresholds: classified.thresholds,
        classification: classified.classification,
        candidates,
        mask,
    })
}

fn hex_bytes(bytes: &[u8]) -> String {
    crate::files::hex_bytes(bytes)
}

#[derive(Clone, Debug, thiserror::Error)]
pub enum CalibrationProfileError {
    #[error(transparent)]
    Mask(#[from] PixelMaskProfileError),
    #[error(transparent)]
    Detection(#[from] HotPixelDetectionProfileError),
}

#[derive(Debug, thiserror::Error)]
pub enum CalibrationAnalysisError {
    #[error(transparent)]
    Profile(#[from] CalibrationProfileError),
    #[error(transparent)]
    Source(#[from] RawEvt3ReadError),
    #[error(transparent)]
    Decode(#[from] Evt3DecodeError),
    #[error(transparent)]
    Markers(#[from] CalibrationMarkerError),
    #[error(
        "raw calibration geometry {container_width}x{container_height} does not match profile geometry {profile_width}x{profile_height}"
    )]
    GeometryMismatch {
        container_width: u32,
        container_height: u32,
        profile_width: u32,
        profile_height: u32,
    },
    #[error("calibration profile geometry {width}x{height} exceeds uint16 bounds")]
    GeometryNotRepresentable { width: u32, height: u32 },
    #[error(
        "calibration workspace needs {bytes} bytes for {pixels} pixels and {phases} phases; limit is {limit}"
    )]
    WorkspaceTooLarge {
        pixels: u64,
        phases: usize,
        bytes: u64,
        limit: u64,
    },
    #[error("calibration candidate limit {candidate_limit} exceeds {limit}")]
    CandidateLimitTooLarge {
        candidate_limit: usize,
        limit: usize,
    },
    #[error(
        "calibration candidate slot index exceeds uint32 for {candidate_limit} candidates: {source}"
    )]
    CandidateSlotOverflow {
        candidate_limit: usize,
        #[source]
        source: std::num::TryFromIntError,
    },
    #[error("raw calibration block sequence {found} does not follow {expected}")]
    SequenceDiscontinuity { expected: u64, found: u64 },
    #[error("raw calibration block {sequence} summary disagrees with decoded records")]
    BlockSummaryMismatch { sequence: u64 },
    #[error("calibration event coordinate ({x},{y}) is outside {width}x{height}")]
    CoordinateOutOfBounds {
        x: u16,
        y: u16,
        width: u16,
        height: u16,
    },
    #[error("calibration phase {phase} pixel {pixel} event count overflows uint32")]
    PixelCountOverflow { phase: usize, pixel: usize },
    #[error("calibration phase durations overflow")]
    DurationOverflow,
    #[error("calibration inter-event interval totals overflow")]
    IntervalOverflow,
    #[error(
        "calibration phase {phase} sensor time regresses from {previous_us} µs to {current_us} µs"
    )]
    SensorTimeRegression {
        phase: usize,
        previous_us: u64,
        current_us: u64,
    },
    #[error("calibration pixel ({x},{y}) has no mask code in the profile")]
    MaskCodeUnavailable { x: u16, y: u16 },
    #[error("calibration hot pixel cannot be packed into the mask: {source}")]
    MaskPlacement {
        #[source]
        source: PixelMaskProfileError,
    },
}
