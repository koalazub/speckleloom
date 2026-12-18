use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeMap, BinaryHeap};

use capture_protocol_core::wire;
use native_stream_types::{
    HotPixelDetectionProfile, HotPixelDetectionProfileError, HotPixelProfile, NativeBatch,
    NativeEvent, PREVIEW_SENSOR_BOUNDS, PixelMaskEncoding, PixelMaskProfile, PixelMaskProfileError,
    PixelMaskSupport, PreviewEdge, SensorGeometry, SensorGeometryError,
};

pub type HotPixelProfileState = capture_protocol_core::HotPixelProfileState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotPixelBaselineStatus {
    Idle,
    Running,
    Completed,
    Cancelled,
    RejectedStaleGeneration,
    RejectedAlreadyRunning,
    RejectedUnknownGeneration,
    RejectedNotIdle,
    RejectedGeometry,
}

impl HotPixelBaselineStatus {
    pub fn wire(self) -> wire::HotPixelBaselineStatus {
        match self {
            Self::Idle => wire::HotPixelBaselineStatus::Idle,
            Self::Running => wire::HotPixelBaselineStatus::Running,
            Self::Completed => wire::HotPixelBaselineStatus::Completed,
            Self::Cancelled => wire::HotPixelBaselineStatus::Cancelled,
            Self::RejectedStaleGeneration => wire::HotPixelBaselineStatus::RejectedStaleGeneration,
            Self::RejectedAlreadyRunning => wire::HotPixelBaselineStatus::RejectedAlreadyRunning,
            Self::RejectedUnknownGeneration => {
                wire::HotPixelBaselineStatus::RejectedUnknownGeneration
            }
            Self::RejectedNotIdle => wire::HotPixelBaselineStatus::RejectedNotIdle,
            Self::RejectedGeometry => wire::HotPixelBaselineStatus::RejectedGeometry,
        }
    }

    pub const fn metadata_name(self) -> &'static str {
        match self {
            Self::Idle => "IDLE",
            Self::Running => "RUNNING",
            Self::Completed => "COMPLETED",
            Self::Cancelled => "CANCELLED",
            Self::RejectedStaleGeneration => "REJECTED_STALE_GENERATION",
            Self::RejectedAlreadyRunning => "REJECTED_ALREADY_RUNNING",
            Self::RejectedUnknownGeneration => "REJECTED_UNKNOWN_GENERATION",
            Self::RejectedNotIdle => "REJECTED_NOT_IDLE",
            Self::RejectedGeometry => "REJECTED_GEOMETRY",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HotPixelCandidate {
    pub x: u16,
    pub y: u16,
    pub event_count: u64,
    pub rate_hz: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HotPixelBaselineReport {
    pub status: HotPixelBaselineStatus,
    pub generation: u64,
    pub mask_profile: PixelMaskProfile,
    pub detection_profile: HotPixelDetectionProfile,
    pub sensor_width: u32,
    pub sensor_height: u32,
    pub start_sensor_time_us: u64,
    pub end_sensor_time_us: u64,
    pub window_duration_us: u64,
    pub sampled_event_count: u64,
    pub median_rate_hz: f64,
    pub threshold_rate_hz: f64,
    pub candidate_count: u32,
    pub overflow_count: u32,
    pub candidates: Vec<HotPixelCandidate>,
    pub pixel_mask: Vec<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HotPixelGeometryError {
    #[error("hot-pixel baseline geometry {width}x{height} is outside the supported sensor bounds")]
    OutsideSensorBounds { width: u32, height: u32 },
    #[error("hot-pixel baseline geometry overflows: {source}")]
    Overflow {
        #[source]
        source: SensorGeometryError,
    },
    #[error("{0}")]
    MaskProfile(#[from] PixelMaskProfileError),
    #[error("{0}")]
    DetectionProfile(#[from] HotPixelDetectionProfileError),
}

#[derive(Debug)]
struct ActiveBaseline {
    generation: u64,
    start_sensor_time_us: u64,
    end_sensor_time_us: u64,
    anchored: bool,
    sampled_event_count: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RankedPixel {
    event_count: u64,
    index: u32,
}

impl Ord for RankedPixel {
    fn cmp(&self, other: &Self) -> Ordering {
        self.event_count
            .cmp(&other.event_count)
            .then_with(|| other.index.cmp(&self.index))
    }
}

impl PartialOrd for RankedPixel {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug)]
pub struct HotPixelDetector {
    profile: HotPixelProfile,
    width: u32,
    height: u32,
    counts: Vec<u64>,
    active: Option<ActiveBaseline>,
    last_generation: u64,
}

impl HotPixelDetector {
    pub fn new(profile: HotPixelProfile) -> Result<Self, HotPixelGeometryError> {
        let width = profile.mask.sensor_width;
        let height = profile.mask.sensor_height;
        let geometry =
            SensorGeometry::new_bounded(width, height, PREVIEW_SENSOR_BOUNDS).map_err(|error| {
                match error {
                    SensorGeometryError::ZeroDimension { .. }
                    | SensorGeometryError::EdgeExceeded { .. }
                    | SensorGeometryError::PixelCountExceeded { .. } => {
                        HotPixelGeometryError::OutsideSensorBounds { width, height }
                    }
                    SensorGeometryError::PixelCountOverflow { .. } => {
                        HotPixelGeometryError::Overflow { source: error }
                    }
                }
            })?;
        let pixels = geometry
            .pixel_count_usize()
            .map_err(|source| HotPixelGeometryError::Overflow { source })?;
        profile.mask.validate()?;
        profile.detection.validate()?;
        Ok(Self {
            profile,
            width: geometry.width(),
            height: geometry.height(),
            counts: vec![0; pixels],
            active: None,
            last_generation: 0,
        })
    }

    pub fn profile(&self) -> HotPixelProfile {
        self.profile
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub fn rejected_geometry_report(
        profile: HotPixelProfile,
        generation: u64,
        sensor_width: u32,
        sensor_height: u32,
    ) -> HotPixelBaselineReport {
        let width = report_edge(sensor_width, profile.mask.sensor_width);
        let height = report_edge(sensor_height, profile.mask.sensor_height);
        let word_count = profile.mask.word_count.max(1);
        HotPixelBaselineReport {
            status: HotPixelBaselineStatus::RejectedGeometry,
            generation,
            mask_profile: PixelMaskProfile {
                sensor_width: width,
                sensor_height: height,
                word_count,
                ..profile.mask
            },
            detection_profile: profile.detection,
            sensor_width: width,
            sensor_height: height,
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
        }
    }

    pub fn start(&mut self, generation: u64, sensor_clock_us: u64) -> HotPixelBaselineReport {
        self.start_internal(generation, Some(sensor_clock_us))
    }

    pub fn start_unanchored(&mut self, generation: u64) -> HotPixelBaselineReport {
        self.start_internal(generation, None)
    }

    fn start_internal(
        &mut self,
        generation: u64,
        sensor_clock_us: Option<u64>,
    ) -> HotPixelBaselineReport {
        if generation == 0 || generation <= self.last_generation {
            return self
                .rejection_report(HotPixelBaselineStatus::RejectedStaleGeneration, generation);
        }
        if self.active.is_some() {
            return self
                .rejection_report(HotPixelBaselineStatus::RejectedAlreadyRunning, generation);
        }
        self.counts.fill(0);
        let start = sensor_clock_us.unwrap_or(0);
        self.active = Some(ActiveBaseline {
            generation,
            start_sensor_time_us: start,
            end_sensor_time_us: start,
            anchored: sensor_clock_us.is_some(),
            sampled_event_count: 0,
        });
        self.last_generation = generation;
        self.empty_report(HotPixelBaselineStatus::Running, generation, start, start)
    }

    pub fn observe(&mut self, batch: &NativeBatch) {
        self.observe_batch(&batch.events, batch.sensor_clock_us);
    }

    pub fn observe_batch(&mut self, events: &[NativeEvent], sensor_clock_us: u64) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
        if !active.anchored {
            active.anchored = true;
            active.start_sensor_time_us =
                events.first().map_or(sensor_clock_us, |event| event.t_us);
            active.end_sensor_time_us = events
                .last()
                .map_or(sensor_clock_us, |event| event.t_us)
                .max(sensor_clock_us);
        } else {
            active.end_sensor_time_us = active.end_sensor_time_us.max(sensor_clock_us);
        }
        let width = self.width;
        let height = self.height;
        for event in events {
            active.sampled_event_count = active.sampled_event_count.saturating_add(1);
            if u32::from(event.x) < width && u32::from(event.y) < height {
                let index = event.y as usize * width as usize + event.x as usize;
                if let Some(count) = self.counts.get_mut(index) {
                    *count = count.saturating_add(1);
                }
            }
        }
    }

    pub fn finish(&mut self, generation: u64) -> HotPixelBaselineReport {
        let Some(active) = self.active.take() else {
            let status = if generation == 0 || generation <= self.last_generation {
                HotPixelBaselineStatus::RejectedStaleGeneration
            } else {
                HotPixelBaselineStatus::RejectedUnknownGeneration
            };
            return self.rejection_report(status, generation);
        };
        if active.generation != generation {
            let status = if generation == 0 || generation <= self.last_generation {
                HotPixelBaselineStatus::RejectedStaleGeneration
            } else {
                HotPixelBaselineStatus::RejectedUnknownGeneration
            };
            self.active = Some(active);
            return self.rejection_report(status, generation);
        }
        let report = self.completed_report(active);
        self.counts.fill(0);
        report
    }

    pub fn cancel(&mut self) -> Option<HotPixelBaselineReport> {
        let active = self.active.take()?;
        let mut report = self.empty_report(
            HotPixelBaselineStatus::Cancelled,
            active.generation,
            active.start_sensor_time_us,
            active.end_sensor_time_us,
        );
        report.sampled_event_count = active.sampled_event_count;
        self.counts.fill(0);
        Some(report)
    }

    fn completed_report(&mut self, active: ActiveBaseline) -> HotPixelBaselineReport {
        let window_duration_us = active
            .end_sensor_time_us
            .saturating_sub(active.start_sensor_time_us);
        let minimum_events = self.profile.detection.minimum_events;
        if active.sampled_event_count < minimum_events || window_duration_us == 0 {
            let mut report = self.empty_report(
                HotPixelBaselineStatus::Completed,
                active.generation,
                active.start_sensor_time_us,
                active.end_sensor_time_us,
            );
            report.sampled_event_count = active.sampled_event_count;
            report.window_duration_us = window_duration_us;
            return report;
        }
        let seconds = window_duration_us as f64 / 1_000_000.0;
        let mut sorted_counts = self.counts.clone();
        let median_count = median_event_count(&mut sorted_counts);
        let median_rate_hz = median_count / seconds;
        let median_multiplier = f64::from(self.profile.detection.median_multiplier);
        let threshold_rate_hz = median_rate_hz * median_multiplier;
        let threshold_count = median_count * median_multiplier;
        let candidate_limit = self.profile.detection.candidate_limit;
        let mut selected = BinaryHeap::with_capacity(candidate_limit + 1);
        let mut qualifying_count = 0_u64;
        for (index, count) in self.counts.iter().copied().enumerate() {
            if count >= minimum_events && count as f64 > threshold_count {
                qualifying_count = qualifying_count.saturating_add(1);
                selected.push(Reverse(RankedPixel {
                    event_count: count,
                    index: index as u32,
                }));
                if selected.len() > candidate_limit {
                    selected.pop();
                }
            }
        }
        let mut ranked = selected
            .into_iter()
            .map(|Reverse(pixel)| pixel)
            .collect::<Vec<_>>();
        ranked.sort_by(|left, right| right.cmp(left));
        let candidates = ranked
            .iter()
            .map(|pixel| {
                let index = pixel.index as usize;
                HotPixelCandidate {
                    x: (index % self.width as usize) as u16,
                    y: (index / self.width as usize) as u16,
                    event_count: pixel.event_count,
                    rate_hz: pixel.event_count as f64 / seconds,
                }
            })
            .collect::<Vec<_>>();
        HotPixelBaselineReport {
            status: HotPixelBaselineStatus::Completed,
            generation: active.generation,
            mask_profile: self.profile.mask,
            detection_profile: self.profile.detection,
            sensor_width: self.width,
            sensor_height: self.height,
            start_sensor_time_us: active.start_sensor_time_us,
            end_sensor_time_us: active.end_sensor_time_us,
            window_duration_us,
            sampled_event_count: active.sampled_event_count,
            median_rate_hz,
            threshold_rate_hz,
            candidate_count: candidates.len() as u32,
            overflow_count: qualifying_count
                .saturating_sub(candidates.len() as u64)
                .min(u64::from(u32::MAX)) as u32,
            pixel_mask: hot_pixel_mask(&self.profile.mask, &candidates),
            candidates,
        }
    }

    fn rejection_report(
        &self,
        status: HotPixelBaselineStatus,
        generation: u64,
    ) -> HotPixelBaselineReport {
        self.empty_report(status, generation, 0, 0)
    }

    fn empty_report(
        &self,
        status: HotPixelBaselineStatus,
        generation: u64,
        start_sensor_time_us: u64,
        end_sensor_time_us: u64,
    ) -> HotPixelBaselineReport {
        HotPixelBaselineReport {
            status,
            generation,
            mask_profile: self.profile.mask,
            detection_profile: self.profile.detection,
            sensor_width: self.width,
            sensor_height: self.height,
            start_sensor_time_us,
            end_sensor_time_us,
            window_duration_us: end_sensor_time_us.saturating_sub(start_sensor_time_us),
            sampled_event_count: 0,
            median_rate_hz: 0.0,
            threshold_rate_hz: 0.0,
            candidate_count: 0,
            overflow_count: 0,
            candidates: Vec::new(),
            pixel_mask: vec![0_u64; self.profile.mask.word_count],
        }
    }
}

fn report_edge(primary: u32, fallback: u32) -> u32 {
    if PreviewEdge::new(primary).is_ok() {
        primary
    } else if PreviewEdge::new(fallback).is_ok() {
        fallback
    } else {
        1
    }
}

fn median_event_count(counts: &mut [u64]) -> f64 {
    let length = counts.len();
    if length == 0 {
        return 0.0;
    }
    let middle = length / 2;
    let upper = {
        let (_, upper, _) = counts.select_nth_unstable(middle);
        *upper
    };
    if length % 2 == 1 {
        upper as f64
    } else {
        let lower = counts
            .get(..middle)
            .and_then(|lower_half| lower_half.iter().copied().max())
            .unwrap_or(0);
        (lower as f64 + upper as f64) / 2.0
    }
}

fn hot_pixel_mask(profile: &PixelMaskProfile, candidates: &[HotPixelCandidate]) -> Vec<u64> {
    let mut mask = vec![0_u64; profile.word_count];
    for (ordinal, candidate) in candidates.iter().enumerate() {
        if profile
            .place_pixel(&mut mask, ordinal, candidate.x, candidate.y)
            .is_err()
        {
            break;
        }
    }
    mask
}

#[derive(Clone, Debug, PartialEq)]
pub enum HotPixelRecordingEvidence<'a> {
    Available(&'a HotPixelBaselineReport),
    Unavailable(&'static str),
}

pub struct HotPixelEvidenceState {
    pub evidence: Option<HotPixelBaselineReport>,
    pub unavailable_reason: &'static str,
}

impl Default for HotPixelEvidenceState {
    fn default() -> Self {
        Self::new()
    }
}

impl HotPixelEvidenceState {
    pub fn new() -> Self {
        Self {
            evidence: None,
            unavailable_reason: "no_completed_baseline",
        }
    }

    pub fn record(&mut self, report: HotPixelBaselineReport) {
        self.evidence = Some(report);
        self.unavailable_reason = "not_applicable";
    }

    pub fn recording_evidence(&self) -> HotPixelRecordingEvidence<'_> {
        match &self.evidence {
            Some(evidence) => HotPixelRecordingEvidence::Available(evidence),
            None => HotPixelRecordingEvidence::Unavailable(self.unavailable_reason),
        }
    }

    fn invalidate(&mut self, reason: &'static str) {
        self.evidence = None;
        self.unavailable_reason = reason;
    }

    pub fn invalidate_for_mask_apply(&mut self) {
        self.invalidate("invalidated_by_mask_apply");
    }

    pub fn invalidate_for_camera_reopen(&mut self) {
        self.invalidate("invalidated_by_camera_reopen");
    }
}

pub struct HotPixelRuntime {
    detector: Option<HotPixelDetector>,
    profile: HotPixelProfileState,
    pub evidence: HotPixelEvidenceState,
}

impl HotPixelRuntime {
    pub fn new(profile: HotPixelProfileState) -> Result<Self, HotPixelGeometryError> {
        let mut evidence = HotPixelEvidenceState::new();
        let detector = match profile.active() {
            Some(profile) => Some(HotPixelDetector::new(profile)?),
            None => {
                if !profile.is_legacy() {
                    evidence.invalidate("unsupported_pixel_mask_profile");
                }
                None
            }
        };
        Ok(Self {
            detector,
            profile,
            evidence,
        })
    }

    pub fn profile(&self) -> HotPixelProfileState {
        self.profile
    }

    pub fn observe(&mut self, events: &[NativeEvent], sensor_clock_us: u64) {
        if let Some(detector) = self.detector.as_mut() {
            detector.observe_batch(events, sensor_clock_us);
        }
    }

    pub fn observe_batch(&mut self, batch: &NativeBatch) {
        self.observe(&batch.events, batch.sensor_clock_us);
    }

    pub fn invalidate_for_mask_apply(&mut self) {
        self.evidence.invalidate_for_mask_apply();
    }

    pub fn invalidate_for_camera_reopen(&mut self) {
        self.evidence.invalidate_for_camera_reopen();
    }

    pub fn recording_evidence(&self) -> HotPixelRecordingEvidence<'_> {
        self.evidence.recording_evidence()
    }

    pub fn start_baseline(
        &mut self,
        recording_requested: bool,
        generation: u64,
    ) -> HotPixelBaselineReport {
        if recording_requested {
            let (width, height) = match self.profile {
                HotPixelProfileState::Active(profile) => {
                    (profile.mask.sensor_width, profile.mask.sensor_height)
                }
                HotPixelProfileState::Unsupported { mask, .. } => {
                    (mask.sensor_width, mask.sensor_height)
                }
                HotPixelProfileState::Legacy => (1, 1),
            };
            return rejected_hot_pixel_report_at(
                self.profile,
                generation,
                width,
                height,
                HotPixelBaselineStatus::RejectedNotIdle,
            )
            .unwrap_or_else(|| {
                rejected_report(
                    self.profile,
                    generation,
                    HotPixelBaselineStatus::RejectedNotIdle,
                )
            });
        }
        match self.detector.as_mut() {
            Some(detector) => detector.start_unanchored(generation),
            None => rejected_report(
                self.profile,
                generation,
                HotPixelBaselineStatus::RejectedGeometry,
            ),
        }
    }

    pub fn stop_baseline(&mut self, generation: u64) -> HotPixelBaselineReport {
        let report = match self.detector.as_mut() {
            Some(detector) => detector.finish(generation),
            None => rejected_report(
                self.profile,
                generation,
                HotPixelBaselineStatus::RejectedGeometry,
            ),
        };
        if report.status == HotPixelBaselineStatus::Completed {
            self.evidence.evidence = Some(report.clone());
        }
        report
    }

    pub fn cancel(&mut self) -> Option<HotPixelBaselineReport> {
        self.detector.as_mut()?.cancel()
    }
}

pub fn rejected_hot_pixel_report(
    profile: HotPixelProfileState,
    generation: u64,
    geometry: SensorGeometry,
    status: HotPixelBaselineStatus,
) -> Option<HotPixelBaselineReport> {
    rejected_hot_pixel_report_at(
        profile,
        generation,
        geometry.width(),
        geometry.height(),
        status,
    )
}

fn rejected_hot_pixel_report_at(
    profile: HotPixelProfileState,
    generation: u64,
    sensor_width: u32,
    sensor_height: u32,
    status: HotPixelBaselineStatus,
) -> Option<HotPixelBaselineReport> {
    let (mask_profile, detection_profile, word_count) = match profile {
        HotPixelProfileState::Active(profile) => {
            (profile.mask, profile.detection, profile.mask.word_count)
        }
        HotPixelProfileState::Unsupported { mask, detection } => (mask, detection, 0),
        HotPixelProfileState::Legacy => return None,
    };
    Some(HotPixelBaselineReport {
        status,
        generation,
        mask_profile,
        detection_profile,
        sensor_width,
        sensor_height,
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

fn rejected_report(
    profile: HotPixelProfileState,
    generation: u64,
    status: HotPixelBaselineStatus,
) -> HotPixelBaselineReport {
    let (mask_profile, detection_profile, word_count) = match profile {
        HotPixelProfileState::Active(profile) => {
            (profile.mask, profile.detection, profile.mask.word_count)
        }
        HotPixelProfileState::Unsupported { mask, detection } => (mask, detection, 0),
        HotPixelProfileState::Legacy => (
            PixelMaskProfile {
                sensor_width: 1,
                sensor_height: 1,
                maximum_entries: 1,
                code_bits: 1,
                word_count: 1,
                word_bits: 1,
                encoding: PixelMaskEncoding::Unsupported,
            },
            HotPixelDetectionProfile {
                median_multiplier: 1,
                minimum_events: 1,
                candidate_limit: 1,
                baseline_window: std::time::Duration::from_secs(1),
            },
            0,
        ),
    };
    HotPixelBaselineReport {
        status,
        generation,
        mask_profile,
        detection_profile,
        sensor_width: mask_profile.sensor_width,
        sensor_height: mask_profile.sensor_height,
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
    }
}

pub fn hot_pixel_report_packet(
    report: &HotPixelBaselineReport,
) -> Result<Vec<u8>, capture_protocol_core::ProtocolError> {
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
    capture_protocol_core::encode_hot_pixel_baseline_report(
        &capture_protocol_core::HotPixelBaselineReport {
            status: report.status.wire(),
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
}

const HOT_PIXEL_EVIDENCE_CANDIDATES: usize = 4;

fn hot_pixel_mask_words_text(mask: &[u64]) -> String {
    mask.iter()
        .map(|word| format!("{word:016x}"))
        .collect::<Vec<_>>()
        .join(",")
}

fn hot_pixel_candidate_summary_text(report: &HotPixelBaselineReport) -> String {
    if report.candidates.is_empty() {
        return "none".to_owned();
    }
    report
        .candidates
        .iter()
        .take(HOT_PIXEL_EVIDENCE_CANDIDATES)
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

pub fn hot_pixel_baseline_metadata(
    source: HotPixelRecordingEvidence<'_>,
) -> BTreeMap<String, String> {
    let unavailable = || "unavailable".to_owned();
    let evidence = match source {
        HotPixelRecordingEvidence::Available(report) => Some(report),
        HotPixelRecordingEvidence::Unavailable(_) => None,
    };
    let (status, missing_reason) = match source {
        HotPixelRecordingEvidence::Available(report) => {
            (report.status.metadata_name().to_owned(), "not_applicable")
        }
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
            evidence.map_or_else(unavailable, |report| report.generation.to_string()),
        ),
        (
            "hot_pixel_baseline_sensor_width".to_owned(),
            evidence.map_or_else(unavailable, |report| report.sensor_width.to_string()),
        ),
        (
            "hot_pixel_baseline_sensor_height".to_owned(),
            evidence.map_or_else(unavailable, |report| report.sensor_height.to_string()),
        ),
        (
            "hot_pixel_baseline_window_us".to_owned(),
            evidence.map_or_else(unavailable, |report| report.window_duration_us.to_string()),
        ),
        (
            "hot_pixel_baseline_sampled_events".to_owned(),
            evidence.map_or_else(unavailable, |report| report.sampled_event_count.to_string()),
        ),
        (
            "hot_pixel_baseline_median_rate_hz".to_owned(),
            evidence.map_or_else(unavailable, |report| format!("{:.6}", report.median_rate_hz)),
        ),
        (
            "hot_pixel_baseline_threshold_rate_hz".to_owned(),
            evidence.map_or_else(unavailable, |report| format!("{:.6}", report.threshold_rate_hz)),
        ),
        (
            "hot_pixel_baseline_candidate_count".to_owned(),
            evidence.map_or_else(unavailable, |report| report.candidate_count.to_string()),
        ),
        (
            "hot_pixel_baseline_overflow_count".to_owned(),
            evidence.map_or_else(unavailable, |report| report.overflow_count.to_string()),
        ),
        (
            "hot_pixel_baseline_mask_profile".to_owned(),
            evidence.map_or_else(unavailable, |report| {
                let mask = report.mask_profile;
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
            evidence.map_or_else(unavailable, |report| {
                let detection = report.detection_profile;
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
            evidence.map_or_else(unavailable, |report| {
                hot_pixel_mask_words_text(&report.pixel_mask)
            }),
        ),
        (
            "hot_pixel_baseline_top_candidates".to_owned(),
            evidence.map_or_else(unavailable, hot_pixel_candidate_summary_text),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::{
        HotPixelBaselineStatus, HotPixelDetector, HotPixelRuntime, hot_pixel_report_packet,
    };
    use native_stream_types::{EVK4_HOT_PIXEL_PROFILE, NativeEvent};

    #[test]
    fn baseline_detects_hot_pixel_and_rejects_stale_generations() {
        let mut detector = HotPixelDetector::new(EVK4_HOT_PIXEL_PROFILE).unwrap();
        assert_eq!(
            detector.start_unanchored(0).status,
            HotPixelBaselineStatus::RejectedStaleGeneration
        );
        assert_eq!(
            detector.start_unanchored(1).status,
            HotPixelBaselineStatus::Running
        );
        let events = (0..500)
            .map(|index| NativeEvent {
                t_us: index * 10,
                x: 9,
                y: 9,
                on: true,
            })
            .chain((0..50).map(|index| NativeEvent {
                t_us: index * 100,
                x: 3,
                y: 4,
                on: true,
            }))
            .collect::<Vec<_>>();
        detector.observe_batch(&events, 5_000);
        let report = detector.finish(1);
        assert_eq!(report.status, HotPixelBaselineStatus::Completed);
        assert_eq!(report.candidate_count, 2);
        assert_eq!(report.candidates[0].x, 9);
        assert_eq!(report.candidates[1].x, 3);
        assert_eq!(report.candidates[1].y, 4);
        assert!(report.pixel_mask.iter().any(|word| *word != 0));
        let packet = hot_pixel_report_packet(&report).unwrap();
        let decoded = capture_protocol_core::decode_hot_pixel_baseline_report(&packet).unwrap();
        assert_eq!(decoded.candidate_count, 2);
        assert_eq!(
            detector.start_unanchored(1).status,
            HotPixelBaselineStatus::RejectedStaleGeneration
        );
    }

    #[test]
    fn detector_rejects_out_of_bounds_and_invalid_profiles_with_typed_errors() {
        use native_stream_types::{
            EVK4_PIXEL_MASK_PROFILE, HotPixelProfile, PixelMaskProfile, PixelMaskProfileError,
        };
        let outside = HotPixelDetector::new(HotPixelProfile {
            mask: PixelMaskProfile {
                sensor_width: 0,
                ..EVK4_PIXEL_MASK_PROFILE
            },
            ..EVK4_HOT_PIXEL_PROFILE
        })
        .unwrap_err();
        assert_eq!(
            outside,
            super::HotPixelGeometryError::OutsideSensorBounds {
                width: 0,
                height: 720,
            }
        );
        let unsupported = HotPixelDetector::new(HotPixelProfile {
            mask: PixelMaskProfile {
                encoding: native_stream_types::PixelMaskEncoding::Unsupported,
                ..EVK4_PIXEL_MASK_PROFILE
            },
            ..EVK4_HOT_PIXEL_PROFILE
        })
        .unwrap_err();
        assert_eq!(
            unsupported,
            super::HotPixelGeometryError::MaskProfile(PixelMaskProfileError::UnsupportedEncoding)
        );
    }

    #[test]
    fn geometry_overflow_preserves_sensor_geometry_source() {
        let source = native_stream_types::SensorGeometryError::PixelCountOverflow {
            width: 65_536,
            height: 65_536,
        };
        let error = super::HotPixelGeometryError::Overflow { source };
        assert_eq!(
            std::error::Error::source(&error).and_then(|source| {
                source.downcast_ref::<native_stream_types::SensorGeometryError>()
            }),
            Some(&source)
        );
        assert!(error.to_string().contains("overflows"));
    }

    #[test]
    fn runtime_rejects_baseline_while_recording_and_cancels_active_baseline() {
        let mut runtime = HotPixelRuntime::new(
            capture_protocol_core::HotPixelProfileState::Active(EVK4_HOT_PIXEL_PROFILE),
        )
        .unwrap();
        assert_eq!(
            runtime.start_baseline(true, 3).status,
            HotPixelBaselineStatus::RejectedNotIdle
        );
        assert_eq!(
            runtime.start_baseline(false, 3).status,
            HotPixelBaselineStatus::Running
        );
        let cancelled = runtime.cancel().unwrap();
        assert_eq!(cancelled.status, HotPixelBaselineStatus::Cancelled);
        assert_eq!(cancelled.generation, 3);
    }
}
