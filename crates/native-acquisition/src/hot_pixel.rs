use std::collections::BTreeMap;

use capture_protocol_core::wire;
use native_stream_types::{
    HotPixelDetectionProfile, HotPixelProfile, NativeEvent, PixelMaskProfile, SensorGeometry,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HotPixelGeometryError {
    OutsideSensorBounds { width: u32, height: u32 },
    Overflow,
    InvalidProfile(String),
}

impl std::fmt::Display for HotPixelGeometryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OutsideSensorBounds { width, height } => {
                write!(
                    formatter,
                    "hot-pixel geometry {width}x{height} is outside sensor bounds"
                )
            }
            Self::Overflow => formatter.write_str("hot-pixel geometry overflows"),
            Self::InvalidProfile(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for HotPixelGeometryError {}

struct ActiveBaseline {
    generation: u64,
    start_sensor_time_us: u64,
    end_sensor_time_us: u64,
    anchored: bool,
    sampled_event_count: u64,
}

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
        profile
            .mask
            .validate()
            .map_err(|error| HotPixelGeometryError::InvalidProfile(error.to_string()))?;
        profile
            .detection
            .validate()
            .map_err(|error| HotPixelGeometryError::InvalidProfile(error.to_string()))?;
        let geometry = SensorGeometry::new_bounded(
            profile.mask.sensor_width,
            profile.mask.sensor_height,
            native_stream_types::PREVIEW_SENSOR_BOUNDS,
        )
        .map_err(|_| HotPixelGeometryError::OutsideSensorBounds {
            width: profile.mask.sensor_width,
            height: profile.mask.sensor_height,
        })?;
        let pixels = geometry
            .pixel_count_usize()
            .map_err(|_| HotPixelGeometryError::Overflow)?;
        Ok(Self {
            profile,
            width: geometry.width(),
            height: geometry.height(),
            counts: vec![0; pixels],
            active: None,
            last_generation: 0,
        })
    }

    pub fn start_unanchored(&mut self, generation: u64) -> HotPixelBaselineReport {
        if generation == 0 || generation <= self.last_generation {
            return self.empty_report(
                HotPixelBaselineStatus::RejectedStaleGeneration,
                generation,
                0,
                0,
            );
        }
        if self.active.is_some() {
            return self.empty_report(
                HotPixelBaselineStatus::RejectedAlreadyRunning,
                generation,
                0,
                0,
            );
        }
        self.counts.fill(0);
        self.active = Some(ActiveBaseline {
            generation,
            start_sensor_time_us: 0,
            end_sensor_time_us: 0,
            anchored: false,
            sampled_event_count: 0,
        });
        self.last_generation = generation;
        self.empty_report(HotPixelBaselineStatus::Running, generation, 0, 0)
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
        for event in events {
            active.sampled_event_count = active.sampled_event_count.saturating_add(1);
            if u32::from(event.x) < self.width && u32::from(event.y) < self.height {
                let index = event.y as usize * self.width as usize + event.x as usize;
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
            return self.empty_report(status, generation, 0, 0);
        };
        if active.generation != generation {
            let status = if generation == 0 || generation <= self.last_generation {
                HotPixelBaselineStatus::RejectedStaleGeneration
            } else {
                HotPixelBaselineStatus::RejectedUnknownGeneration
            };
            let report = self.empty_report(status, generation, 0, 0);
            self.active = Some(active);
            return report;
        }
        self.completed_report(active)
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
        if active.sampled_event_count < self.profile.detection.minimum_events
            || window_duration_us == 0
        {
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
        let mut sorted = self.counts.clone();
        sorted.sort_unstable();
        let middle = sorted.len() / 2;
        let median_count = if sorted.len().is_multiple_of(2) && middle > 0 {
            (sorted[middle - 1] + sorted[middle]) as f64 / 2.0
        } else {
            sorted.get(middle).copied().unwrap_or(0) as f64
        };
        let median_rate_hz = median_count / seconds;
        let threshold_rate_hz =
            median_rate_hz * f64::from(self.profile.detection.median_multiplier);
        let threshold_count = median_count * f64::from(self.profile.detection.median_multiplier);
        let mut candidates = Vec::new();
        let mut qualifying = 0u64;
        for (index, count) in self.counts.iter().copied().enumerate() {
            if count >= self.profile.detection.minimum_events && count as f64 > threshold_count {
                qualifying = qualifying.saturating_add(1);
                candidates.push((
                    count,
                    index,
                    HotPixelCandidate {
                        x: (index % self.width as usize) as u16,
                        y: (index / self.width as usize) as u16,
                        event_count: count,
                        rate_hz: count as f64 / seconds,
                    },
                ));
            }
        }
        candidates.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
        let limit = self.profile.detection.candidate_limit;
        let overflow_count = qualifying
            .saturating_sub(candidates.len().min(limit) as u64)
            .min(u64::from(u32::MAX)) as u32;
        candidates.truncate(limit);
        let candidates: Vec<HotPixelCandidate> = candidates
            .into_iter()
            .map(|(_, _, candidate)| candidate)
            .collect();
        let mut pixel_mask = vec![0_u64; self.profile.mask.word_count];
        for (ordinal, candidate) in candidates.iter().enumerate() {
            if self
                .profile
                .mask
                .place_pixel(&mut pixel_mask, ordinal, candidate.x, candidate.y)
                .is_err()
            {
                break;
            }
        }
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
            overflow_count,
            candidates,
            pixel_mask,
        }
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HotPixelRecordingEvidence {
    Available(HotPixelBaselineStatus),
    Unavailable(&'static str),
}

pub struct HotPixelEvidenceState {
    pub evidence: Option<HotPixelBaselineReport>,
    pub unavailable_reason: &'static str,
}

impl Default for HotPixelEvidenceState {
    fn default() -> Self {
        Self {
            evidence: None,
            unavailable_reason: "no_completed_baseline",
        }
    }
}

impl HotPixelEvidenceState {
    pub fn recording_evidence(&self) -> HotPixelRecordingEvidence {
        match &self.evidence {
            Some(evidence) => HotPixelRecordingEvidence::Available(evidence.status),
            None => HotPixelRecordingEvidence::Unavailable(self.unavailable_reason),
        }
    }

    fn invalidate(&mut self, reason: &'static str) {
        self.evidence = None;
        self.unavailable_reason = reason;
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
    pub fn new(profile: HotPixelProfileState) -> Result<Self, String> {
        let mut evidence = HotPixelEvidenceState::default();
        let detector = match profile.active() {
            Some(profile) => {
                Some(HotPixelDetector::new(profile).map_err(|error| error.to_string())?)
            }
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

    pub fn observe(&mut self, events: &[NativeEvent], sensor_clock_us: u64) {
        if let Some(detector) = self.detector.as_mut() {
            detector.observe_batch(events, sensor_clock_us);
        }
    }

    pub fn invalidate_for_mask_apply(&mut self) {
        self.evidence.invalidate("invalidated_by_mask_apply");
    }

    pub fn invalidate_for_camera_reopen(&mut self) {
        self.evidence.invalidate("invalidated_by_camera_reopen");
    }

    pub fn recording_evidence(&self) -> HotPixelRecordingEvidence {
        self.evidence.recording_evidence()
    }

    pub fn start_baseline(
        &mut self,
        recording_requested: bool,
        generation: u64,
    ) -> HotPixelBaselineReport {
        if recording_requested {
            return rejected_report(
                self.profile,
                generation,
                HotPixelBaselineStatus::RejectedNotIdle,
            );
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
                encoding: native_stream_types::PixelMaskEncoding::Unsupported,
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

pub fn hot_pixel_report_packet(report: &HotPixelBaselineReport) -> Result<Vec<u8>, String> {
    let profile = if report.mask_profile.support()
        == native_stream_types::PixelMaskSupport::Supported
        && report.status != HotPixelBaselineStatus::RejectedGeometry
    {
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
    .map_err(|error| format!("could not encode the hot-pixel baseline report: {error}"))
}

pub fn hot_pixel_baseline_metadata(
    evidence: HotPixelRecordingEvidence,
) -> BTreeMap<String, String> {
    let (status, missing_reason) = match evidence {
        HotPixelRecordingEvidence::Available(status) => (
            status.metadata_name().to_owned(),
            "not_applicable".to_owned(),
        ),
        HotPixelRecordingEvidence::Unavailable(reason) => {
            ("unavailable".to_owned(), reason.to_owned())
        }
    };
    BTreeMap::from([
        ("hot_pixel_baseline_status".to_owned(), status),
        (
            "hot_pixel_baseline_missing_reason".to_owned(),
            missing_reason,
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
