use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    fmt::{Display, Formatter},
    future::Future,
    io::{BufRead, BufReader},
    path::PathBuf,
    pin::Pin,
    process::{Command, Stdio},
    sync::{
        Arc, Condvar, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
    },
    task::{Context as TaskContext, Poll, Waker},
    thread,
    time::{Duration, Instant},
};

use crate::capture_protocol::{
    self, Diagnostics, HotPixelBaselineReport, HotPixelCandidateReport, UiCommand,
    configuration::{self, ConfigurationState, Evk4DeviceCapabilities},
    recording_context::{self, RecordingContext},
};
use crate::command_state::ControlDeliveryFailure;
use crate::replay_analysis_ui::{
    ReplayAnalysisProgressEvent, ReplayAnalysisReady, ReplayAnalysisRequest, ReplayAnalysisResult,
    ReplayExportCancelRequest, ReplayOperation,
};
use crate::session_diagnostics::{MAX_SESSION_DIAGNOSTICS, SessionDiagnostic};
use native_stream_types::{HotPixelProfile, PixelMaskProfileError};

mod control_pipe;
use control_pipe::ControlPipe;

const STDERR_LIMIT: usize = 4096;
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Starting,
    Running,
    Stopping,
    Completed,
    Error,
}

impl Phase {
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Starting | Self::Running | Self::Stopping)
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionReason {
    NaturalEnd,
    OperatorStop,
    Failed,
}

fn completion_reason_for(phase: &Phase, stopping: bool) -> Option<CompletionReason> {
    match phase {
        Phase::Completed if stopping => Some(CompletionReason::OperatorStop),
        Phase::Completed => Some(CompletionReason::NaturalEnd),
        Phase::Error => Some(CompletionReason::Failed),
        Phase::Idle | Phase::Starting | Phase::Running | Phase::Stopping => None,
    }
}

#[derive(Clone, Debug)]
pub enum ReplayAnalysisEvent {
    Progress(ReplayAnalysisProgressEvent),
    Result(Box<ReplayAnalysisResult>),
}

#[derive(Clone, Debug)]
pub struct PreviewFrame {
    pub sequence: u64,
    pub sensor_clock_us: u64,
    pub positive_count: u64,
    pub negative_count: u64,
    pub image: Arc<gpui::RenderImage>,
    pub sensor_width: u32,
    pub sensor_height: u32,
}

impl PreviewFrame {
    fn make_image(
        pixels: &[u8],
        width: u32,
        height: u32,
    ) -> Option<(Arc<gpui::RenderImage>, u64, u64)> {
        const PALETTE: [[u8; 4]; 3] = [[0, 0, 0, 255], [255, 205, 0, 255], [0, 184, 255, 255]];
        let mut bgra = vec![0; pixels.len() * 4];
        let mut positive_count = 0u64;
        let mut negative_count = 0u64;
        for (pixel, target) in pixels.iter().zip(bgra.as_chunks_mut::<4>().0.iter_mut()) {
            match pixel {
                1 => positive_count += 1,
                2 => negative_count += 1,
                _ => {}
            }
            let color = PALETTE
                .get(usize::from(*pixel))
                .copied()
                .unwrap_or([0, 0, 0, 255]);
            target.copy_from_slice(&color);
        }
        let buffer = image::RgbaImage::from_raw(width, height, bgra)?;
        Some((
            Arc::new(gpui::RenderImage::new(vec![image::Frame::new(buffer)])),
            positive_count,
            negative_count,
        ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotPixelBaselineCancellationReason {
    CameraReopen,
    SessionGenerationChanged,
    SourceNotReady,
    CalibratedRecordingStopped,
    WorkerReported,
}

impl HotPixelBaselineCancellationReason {
    fn copy(self) -> &'static str {
        match self {
            Self::CameraReopen => "the camera reopened",
            Self::SessionGenerationChanged => "the camera session generation changed",
            Self::SourceNotReady => "the camera source stopped being ready",
            Self::CalibratedRecordingStopped => "Calibrate and Record stopped",
            Self::WorkerReported => "the camera worker cancelled the baseline",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HotPixelBaselineCancellation {
    pub generation: u64,
    pub reason: HotPixelBaselineCancellationReason,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HotPixelBaselineLifecycle {
    Idle,
    Running {
        generation: u64,
        stop_requested: bool,
    },
    Completed {
        report: HotPixelBaselineReport,
    },
    Cancelled {
        generation: u64,
        reason: HotPixelBaselineCancellationReason,
    },
    Rejected {
        generation: u64,
        message: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotPixelBaselineStartError {
    AlreadyRunning { generation: u64 },
    GenerationExhausted,
}

impl HotPixelBaselineStartError {
    fn copy(self) -> String {
        match self {
            Self::AlreadyRunning { .. } => {
                "a hot-pixel baseline is already awaiting a report; stop it first".into()
            }
            Self::GenerationExhausted => "hot-pixel baseline generation is exhausted".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotPixelBaselineStopError {
    NotRunning,
    AlreadyStopping { generation: u64 },
}

impl HotPixelBaselineStopError {
    fn copy(self) -> String {
        match self {
            Self::NotRunning => "no hot-pixel baseline is awaiting a report".into(),
            Self::AlreadyStopping { .. } => "the hot-pixel baseline is already finishing".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotPixelBaselineReportDisposition {
    Transitioned,
    Recorded,
    StaleGeneration,
    CancelledGeneration,
    InvalidGeneration,
}

impl HotPixelBaselineReportDisposition {
    fn is_accepted(self) -> bool {
        matches!(self, Self::Transitioned | Self::Recorded)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct HotPixelBaselineState {
    pub lifecycle: HotPixelBaselineLifecycle,
    pub next_generation: u64,
    pub latest_report: Option<HotPixelBaselineReport>,
}

impl Default for HotPixelBaselineState {
    fn default() -> Self {
        Self {
            lifecycle: HotPixelBaselineLifecycle::Idle,
            next_generation: 1,
            latest_report: None,
        }
    }
}

impl HotPixelBaselineState {
    pub fn requested_generation(&self) -> u64 {
        self.next_generation.saturating_sub(1)
    }

    pub fn awaiting_generation(&self) -> Option<u64> {
        match self.lifecycle {
            HotPixelBaselineLifecycle::Running { generation, .. } => Some(generation),
            HotPixelBaselineLifecycle::Idle
            | HotPixelBaselineLifecycle::Completed { .. }
            | HotPixelBaselineLifecycle::Cancelled { .. }
            | HotPixelBaselineLifecycle::Rejected { .. } => None,
        }
    }

    pub fn is_running(&self) -> bool {
        matches!(self.lifecycle, HotPixelBaselineLifecycle::Running { .. })
    }

    pub fn stop_requested(&self) -> bool {
        matches!(
            self.lifecycle,
            HotPixelBaselineLifecycle::Running {
                stop_requested: true,
                ..
            }
        )
    }

    pub fn cancellation(&self) -> Option<HotPixelBaselineCancellation> {
        match self.lifecycle {
            HotPixelBaselineLifecycle::Cancelled { generation, reason } => {
                Some(HotPixelBaselineCancellation { generation, reason })
            }
            HotPixelBaselineLifecycle::Idle
            | HotPixelBaselineLifecycle::Running { .. }
            | HotPixelBaselineLifecycle::Completed { .. }
            | HotPixelBaselineLifecycle::Rejected { .. } => None,
        }
    }

    pub fn failure_message(&self) -> Option<&str> {
        match &self.lifecycle {
            HotPixelBaselineLifecycle::Rejected { message, .. } => Some(message),
            HotPixelBaselineLifecycle::Idle
            | HotPixelBaselineLifecycle::Running { .. }
            | HotPixelBaselineLifecycle::Completed { .. }
            | HotPixelBaselineLifecycle::Cancelled { .. } => None,
        }
    }

    fn request_start(&mut self) -> Result<u64, HotPixelBaselineStartError> {
        if let HotPixelBaselineLifecycle::Running { generation, .. } = self.lifecycle {
            return Err(HotPixelBaselineStartError::AlreadyRunning { generation });
        }
        let generation = self.next_generation;
        self.next_generation = generation
            .checked_add(1)
            .ok_or(HotPixelBaselineStartError::GenerationExhausted)?;
        self.lifecycle = HotPixelBaselineLifecycle::Running {
            generation,
            stop_requested: false,
        };
        Ok(generation)
    }

    fn request_stop(&mut self) -> Result<u64, HotPixelBaselineStopError> {
        match self.lifecycle {
            HotPixelBaselineLifecycle::Running {
                generation,
                stop_requested: false,
            } => {
                self.lifecycle = HotPixelBaselineLifecycle::Running {
                    generation,
                    stop_requested: true,
                };
                Ok(generation)
            }
            HotPixelBaselineLifecycle::Running {
                generation,
                stop_requested: true,
            } => Err(HotPixelBaselineStopError::AlreadyStopping { generation }),
            HotPixelBaselineLifecycle::Idle
            | HotPixelBaselineLifecycle::Completed { .. }
            | HotPixelBaselineLifecycle::Cancelled { .. }
            | HotPixelBaselineLifecycle::Rejected { .. } => {
                Err(HotPixelBaselineStopError::NotRunning)
            }
        }
    }

    fn fail(&mut self, generation: u64, message: &str) -> bool {
        match self.lifecycle {
            HotPixelBaselineLifecycle::Running {
                generation: active, ..
            } if active == generation => {
                self.lifecycle = HotPixelBaselineLifecycle::Rejected {
                    generation,
                    message: message.to_owned(),
                };
                true
            }
            HotPixelBaselineLifecycle::Idle
            | HotPixelBaselineLifecycle::Running { .. }
            | HotPixelBaselineLifecycle::Completed { .. }
            | HotPixelBaselineLifecycle::Cancelled { .. }
            | HotPixelBaselineLifecycle::Rejected { .. } => false,
        }
    }

    fn accept_report(
        &mut self,
        report: &HotPixelBaselineReport,
    ) -> HotPixelBaselineReportDisposition {
        if report.generation == 0 {
            return HotPixelBaselineReportDisposition::InvalidGeneration;
        }
        if self
            .latest_report
            .as_ref()
            .is_some_and(|latest| report.generation < latest.generation)
        {
            return HotPixelBaselineReportDisposition::StaleGeneration;
        }
        if let HotPixelBaselineLifecycle::Cancelled { generation, .. } = self.lifecycle
            && generation == report.generation
            && report.status != capture_protocol::wire::HotPixelBaselineStatus::Cancelled
        {
            return HotPixelBaselineReportDisposition::CancelledGeneration;
        }
        if let HotPixelBaselineLifecycle::Completed { report: current } = &self.lifecycle
            && current.generation == report.generation
            && report.status == capture_protocol::wire::HotPixelBaselineStatus::Completed
        {
            self.lifecycle = HotPixelBaselineLifecycle::Completed {
                report: report.clone(),
            };
            self.latest_report = Some(report.clone());
            return HotPixelBaselineReportDisposition::Recorded;
        }
        let mut disposition = HotPixelBaselineReportDisposition::Recorded;
        if let HotPixelBaselineLifecycle::Running {
            generation,
            stop_requested,
        } = self.lifecycle
            && generation == report.generation
        {
            self.lifecycle = match report.status {
                capture_protocol::wire::HotPixelBaselineStatus::Idle => {
                    HotPixelBaselineLifecycle::Idle
                }
                capture_protocol::wire::HotPixelBaselineStatus::Running => {
                    HotPixelBaselineLifecycle::Running {
                        generation,
                        stop_requested,
                    }
                }
                capture_protocol::wire::HotPixelBaselineStatus::Completed => {
                    HotPixelBaselineLifecycle::Completed {
                        report: report.clone(),
                    }
                }
                capture_protocol::wire::HotPixelBaselineStatus::Cancelled => {
                    HotPixelBaselineLifecycle::Cancelled {
                        generation,
                        reason: HotPixelBaselineCancellationReason::WorkerReported,
                    }
                }
                status => HotPixelBaselineLifecycle::Rejected {
                    generation,
                    message: format!(
                        "the camera reported {}",
                        hot_pixel_baseline_status_copy(status)
                    ),
                },
            };
            disposition = HotPixelBaselineReportDisposition::Transitioned;
        }
        self.latest_report = Some(report.clone());
        disposition
    }

    fn cancel(
        &mut self,
        reason: HotPixelBaselineCancellationReason,
    ) -> Option<HotPixelBaselineCancellation> {
        let generation = self.awaiting_generation()?;
        let cancellation = HotPixelBaselineCancellation { generation, reason };
        self.lifecycle = HotPixelBaselineLifecycle::Cancelled { generation, reason };
        if let Some(latest) = self
            .latest_report
            .as_ref()
            .filter(|report| report.generation <= generation)
        {
            let pixel_mask = match latest.profile.mask_profile() {
                Some(mask) if mask.support().is_supported() => vec![0; mask.word_count],
                Some(_) | None => Vec::new(),
            };
            let cancelled_report = HotPixelBaselineReport {
                status: capture_protocol::wire::HotPixelBaselineStatus::Cancelled,
                generation,
                sensor_width: latest.sensor_width,
                sensor_height: latest.sensor_height,
                start_sensor_time_us: 0,
                end_sensor_time_us: 0,
                window_duration_us: 0,
                sampled_event_count: 0,
                median_rate_hz: 0.0,
                threshold_rate_hz: 0.0,
                candidate_count: 0,
                overflow_count: 0,
                candidates: Vec::new(),
                profile: latest.profile,
                pixel_mask,
            };
            self.latest_report = Some(cancelled_report);
        }
        Some(cancellation)
    }

    #[cfg(test)]
    pub fn report_is_current(&self) -> bool {
        let requested = self.requested_generation();
        requested != 0
            && self
                .latest_report
                .as_ref()
                .is_some_and(|report| report.generation == requested)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotPixelCalibrationUnavailableReason {
    NoBaseline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotPixelCalibrationInvalidationReason {
    ConfigurationApplySubmitted,
    CameraReopenSubmitted,
    CameraReopened,
    MaskChanged,
    SessionGenerationChanged,
    ConfigurationRejected,
}

impl HotPixelCalibrationInvalidationReason {
    fn copy(self) -> &'static str {
        match self {
            Self::ConfigurationApplySubmitted => "a configuration apply was submitted",
            Self::CameraReopenSubmitted => "a camera reopen was submitted",
            Self::CameraReopened => "the camera reopened",
            Self::MaskChanged => "the mask changed",
            Self::SessionGenerationChanged => "the camera session generation changed",
            Self::ConfigurationRejected => "the camera rejected the configuration",
        }
    }
}

fn hot_pixel_baseline_status_copy(
    status: capture_protocol::wire::HotPixelBaselineStatus,
) -> &'static str {
    match status {
        capture_protocol::wire::HotPixelBaselineStatus::Idle => "idle",
        capture_protocol::wire::HotPixelBaselineStatus::Running => "still running",
        capture_protocol::wire::HotPixelBaselineStatus::Completed => "completed",
        capture_protocol::wire::HotPixelBaselineStatus::Cancelled => "cancelled",
        capture_protocol::wire::HotPixelBaselineStatus::RejectedStaleGeneration => {
            "a stale generation"
        }
        capture_protocol::wire::HotPixelBaselineStatus::RejectedAlreadyRunning => {
            "a baseline already running"
        }
        capture_protocol::wire::HotPixelBaselineStatus::RejectedUnknownGeneration => {
            "an unknown generation"
        }
        capture_protocol::wire::HotPixelBaselineStatus::RejectedNotIdle => "recording not idle",
        capture_protocol::wire::HotPixelBaselineStatus::RejectedGeometry => {
            "an unsupported geometry"
        }
        _ => "an unknown status",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotPixelCalibrationStatus {
    Unavailable(HotPixelCalibrationUnavailableReason),
    AwaitingVerification,
    Current,
    Invalidated(HotPixelCalibrationInvalidationReason),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotPixelCalibrationSlot {
    pub slot: usize,
    pub x: u16,
    pub y: u16,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HotPixelCalibrationRecord {
    pub pre_mask_report: HotPixelBaselineReport,
    pub pre_mask_generation: u64,
    pub selected_slots: Vec<HotPixelCalibrationSlot>,
    pub applied_mask_words: Vec<u64>,
    pub configuration_request_id: u64,
    pub applied_session_generation: u64,
    pub reopened_session_generation: Option<u64>,
    pub verification_floor_generation: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum HotPixelCalibrationEvidence {
    #[default]
    None,
    AwaitingVerification {
        record: Box<HotPixelCalibrationRecord>,
    },
    Current {
        record: Box<HotPixelCalibrationRecord>,
        post_mask_report: Box<HotPixelBaselineReport>,
    },
    Invalidated {
        record: Box<HotPixelCalibrationRecord>,
        reason: HotPixelCalibrationInvalidationReason,
    },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HotPixelCalibrationState {
    evidence: HotPixelCalibrationEvidence,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HotPixelMaskApplication {
    pub pre_mask_report: HotPixelBaselineReport,
    pub selected_slots: Vec<HotPixelCalibrationSlot>,
    pub applied_mask_words: Vec<u64>,
}

impl HotPixelCalibrationState {
    pub fn status(&self) -> HotPixelCalibrationStatus {
        match &self.evidence {
            HotPixelCalibrationEvidence::None => HotPixelCalibrationStatus::Unavailable(
                HotPixelCalibrationUnavailableReason::NoBaseline,
            ),
            HotPixelCalibrationEvidence::AwaitingVerification { .. } => {
                HotPixelCalibrationStatus::AwaitingVerification
            }
            HotPixelCalibrationEvidence::Current { .. } => HotPixelCalibrationStatus::Current,
            HotPixelCalibrationEvidence::Invalidated { reason, .. } => {
                HotPixelCalibrationStatus::Invalidated(*reason)
            }
        }
    }

    pub fn is_current(&self) -> bool {
        matches!(self.evidence, HotPixelCalibrationEvidence::Current { .. })
    }

    pub fn current_post_mask_report(&self) -> Option<&HotPixelBaselineReport> {
        match &self.evidence {
            HotPixelCalibrationEvidence::Current {
                post_mask_report, ..
            } => Some(post_mask_report),
            HotPixelCalibrationEvidence::None
            | HotPixelCalibrationEvidence::AwaitingVerification { .. }
            | HotPixelCalibrationEvidence::Invalidated { .. } => None,
        }
    }

    pub fn record(&self) -> Option<&HotPixelCalibrationRecord> {
        match &self.evidence {
            HotPixelCalibrationEvidence::None => None,
            HotPixelCalibrationEvidence::AwaitingVerification { record }
            | HotPixelCalibrationEvidence::Current { record, .. }
            | HotPixelCalibrationEvidence::Invalidated { record, .. } => Some(record),
        }
    }

    fn record_mut(&mut self) -> Option<&mut HotPixelCalibrationRecord> {
        match &mut self.evidence {
            HotPixelCalibrationEvidence::None => None,
            HotPixelCalibrationEvidence::AwaitingVerification { record }
            | HotPixelCalibrationEvidence::Current { record, .. }
            | HotPixelCalibrationEvidence::Invalidated { record, .. } => Some(record),
        }
    }

    fn begin_application(&mut self, record: HotPixelCalibrationRecord) {
        self.evidence = HotPixelCalibrationEvidence::AwaitingVerification {
            record: Box::new(record),
        };
    }

    fn invalidate(&mut self, reason: HotPixelCalibrationInvalidationReason) {
        let record = match std::mem::take(&mut self.evidence) {
            HotPixelCalibrationEvidence::None => return,
            HotPixelCalibrationEvidence::AwaitingVerification { record }
            | HotPixelCalibrationEvidence::Current { record, .. }
            | HotPixelCalibrationEvidence::Invalidated { record, .. } => record,
        };
        self.evidence = HotPixelCalibrationEvidence::Invalidated { record, reason };
    }

    fn camera_reopen_submitted(&mut self) {
        if matches!(
            self.evidence,
            HotPixelCalibrationEvidence::None
                | HotPixelCalibrationEvidence::AwaitingVerification { .. }
        ) {
            return;
        }
        self.invalidate(HotPixelCalibrationInvalidationReason::CameraReopenSubmitted);
    }

    fn camera_reopened(&mut self, session_generation: u64, requested_generation: u64) {
        let Some(record) = self.record_mut() else {
            return;
        };
        record.reopened_session_generation = Some(session_generation);
        record.verification_floor_generation = record
            .verification_floor_generation
            .max(requested_generation);
        if !matches!(
            self.evidence,
            HotPixelCalibrationEvidence::AwaitingVerification { .. }
        ) {
            self.invalidate(HotPixelCalibrationInvalidationReason::CameraReopened);
        }
    }

    fn session_generation_changed(&mut self) {
        self.invalidate(HotPixelCalibrationInvalidationReason::SessionGenerationChanged);
    }

    fn configuration_rejected(&mut self, session_generation: u64, request_id: u64) {
        if self.record().is_some_and(|record| {
            record.applied_session_generation == session_generation
                && record.configuration_request_id == request_id
        }) {
            self.invalidate(HotPixelCalibrationInvalidationReason::ConfigurationRejected);
        }
    }

    fn observe_applied_mask(&mut self, mask: &[u64]) {
        if self
            .record()
            .is_some_and(|record| record.applied_mask_words.as_slice() != mask)
        {
            self.invalidate(HotPixelCalibrationInvalidationReason::MaskChanged);
        }
    }

    fn attach_post_mask_report(
        &mut self,
        report: &HotPixelBaselineReport,
        active_session_generation: Option<u64>,
        active_mask: Option<&[u64]>,
        requested_generation: u64,
    ) -> bool {
        let HotPixelCalibrationEvidence::AwaitingVerification { record } =
            std::mem::take(&mut self.evidence)
        else {
            return false;
        };
        let expected_session = record
            .reopened_session_generation
            .unwrap_or(record.applied_session_generation);
        let accepted = report.status == capture_protocol::wire::HotPixelBaselineStatus::Completed
            && report.generation > record.pre_mask_generation
            && report.generation > record.verification_floor_generation
            && report.generation == requested_generation
            && active_session_generation == Some(expected_session)
            && active_mask == Some(record.applied_mask_words.as_slice());
        if !accepted {
            self.evidence = HotPixelCalibrationEvidence::AwaitingVerification { record };
            return false;
        }
        self.evidence = HotPixelCalibrationEvidence::Current {
            record,
            post_mask_report: Box::new(report.clone()),
        };
        true
    }
}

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

    fn from_stage(stage: CalibratedRecordingStage) -> Option<Self> {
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
            "{} cancelled: {}; recording was not started.",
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
        request: (u64, u64),
        mask: CalibratedRecordingMask,
    },
    ReopenSubmitted {
        request: (u64, u64),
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
        request: (u64, u64),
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
        request: (u64, u64),
        mask: CalibratedRecordingMask,
    ) -> Result<(), CalibratedRecordingTransitionError> {
        let Self::Active { phase, .. } = self else {
            return Err(CalibratedRecordingTransitionError::NotActive);
        };
        if !matches!(phase, CalibratedRecordingPhase::ApplySubmitted { .. }) {
            return Err(CalibratedRecordingTransitionError::InvalidTransition(
                phase.stage(),
            ));
        }
        *phase = CalibratedRecordingPhase::ReopenSubmitted { request, mask };
        Ok(())
    }

    pub fn begin_verification(
        &mut self,
        generation: u64,
        started_at: Instant,
        mask: CalibratedRecordingMask,
    ) -> Result<(), CalibratedRecordingTransitionError> {
        let Self::Active { phase, .. } = self else {
            return Err(CalibratedRecordingTransitionError::NotActive);
        };
        if !matches!(phase, CalibratedRecordingPhase::ReopenSubmitted { .. }) {
            return Err(CalibratedRecordingTransitionError::InvalidTransition(
                phase.stage(),
            ));
        }
        *phase = CalibratedRecordingPhase::VerificationMeasuring {
            generation,
            started_at,
            mask,
        };
        Ok(())
    }

    pub fn begin_recording_start(
        &mut self,
        mask: CalibratedRecordingMask,
    ) -> Result<(), CalibratedRecordingTransitionError> {
        let Self::Active { phase, .. } = self else {
            return Err(CalibratedRecordingTransitionError::NotActive);
        };
        if !matches!(
            phase,
            CalibratedRecordingPhase::VerificationMeasuring { .. }
                | CalibratedRecordingPhase::VerificationStopping { .. }
        ) {
            return Err(CalibratedRecordingTransitionError::InvalidTransition(
                phase.stage(),
            ));
        }
        *phase = CalibratedRecordingPhase::RecordingStart { mask };
        Ok(())
    }

    pub fn complete_verification(
        &mut self,
        mask: CalibratedRecordingMask,
    ) -> Result<(), CalibratedRecordingTransitionError> {
        self.finish(mask, CalibratedRecordingStage::Verification, |mask| {
            CalibratedRecordingOutcome::Completed { mask }
        })
    }

    pub fn complete_recording_start(
        &mut self,
        mask: CalibratedRecordingMask,
    ) -> Result<(), CalibratedRecordingTransitionError> {
        self.finish(mask, CalibratedRecordingStage::RecordingStart, |mask| {
            CalibratedRecordingOutcome::Completed { mask }
        })
    }

    fn finish(
        &mut self,
        mask: CalibratedRecordingMask,
        expected: CalibratedRecordingStage,
        outcome: impl FnOnce(CalibratedRecordingMask) -> CalibratedRecordingOutcome,
    ) -> Result<(), CalibratedRecordingTransitionError> {
        let Self::Active { plan, phase } = self else {
            return Err(CalibratedRecordingTransitionError::NotActive);
        };
        let matches_expected = match expected {
            CalibratedRecordingStage::Verification => matches!(
                phase,
                CalibratedRecordingPhase::VerificationMeasuring { .. }
                    | CalibratedRecordingPhase::VerificationStopping { .. }
            ),
            CalibratedRecordingStage::RecordingStart => {
                matches!(phase, CalibratedRecordingPhase::RecordingStart { .. })
            }
            _ => false,
        };
        if !matches_expected {
            return Err(CalibratedRecordingTransitionError::InvalidTransition(
                phase.stage(),
            ));
        }
        *self = Self::Terminal {
            plan: plan.clone(),
            outcome: outcome(mask),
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

enum CalibratedRecordingDecision {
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

fn calibrated_failure(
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

fn calibrated_deadline_due(started_at: Instant, window: Duration, now: Instant) -> bool {
    now.saturating_duration_since(started_at) >= window
}

fn calibrated_recording_decision(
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

fn calibrated_baseline_decision(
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

fn calibrated_apply_decision(
    _plan: &CalibratedRecordingPlan,
    request: (u64, u64),
    mask: &CalibratedRecordingMask,
    snapshot: &Snapshot,
) -> CalibratedRecordingDecision {
    let (session_generation, request_id) = request;
    if let Some(pending) = snapshot.pending_configuration_request {
        if pending != request {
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
                format!("the calibration is unavailable: {reason:?}"),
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

fn calibrated_reopen_decision(
    plan: &CalibratedRecordingPlan,
    request: (u64, u64),
    _mask: &CalibratedRecordingMask,
    snapshot: &Snapshot,
) -> CalibratedRecordingDecision {
    let (session_generation, request_id) = request;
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
        if pending != request {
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
                "the reopened calibration is {:?}, not awaiting verification",
                snapshot.hot_pixel_calibration.status()
            ),
        );
    }
    CalibratedRecordingDecision::StartVerification
}

fn calibrated_verification_decision(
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

fn calibrated_recording_start_decision(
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
                "recording requires a current calibration; the flow state is {:?}",
                snapshot.hot_pixel_calibration.status()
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

fn calibrated_recording_mask(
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

fn calibrated_recording_configuration(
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
            format!("{error:?}"),
        )
    })?;
    let mut state = state;
    state.requested = requested;
    Ok(state)
}

struct CalibratedAdvanceGuard<'a>(&'a AtomicBool);

impl Drop for CalibratedAdvanceGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn hot_pixel_active_profile(
    state: capture_protocol::HotPixelProfileState,
) -> Result<HotPixelProfile, String> {
    match state {
        capture_protocol::HotPixelProfileState::Active(profile) => {
            profile
                .mask
                .validate()
                .map_err(|error: PixelMaskProfileError| {
                    format!("hot-pixel mask profile is invalid: {error}")
                })?;
            profile
                .detection
                .validate()
                .map_err(|error| format!("hot-pixel detection profile is invalid: {error}"))?;
            Ok(profile)
        }
        capture_protocol::HotPixelProfileState::Legacy => Err(
            "the baseline report carries legacy profile data without a pixel-mask profile; this build will not infer a sensor mask".into(),
        ),
        capture_protocol::HotPixelProfileState::Unsupported { .. } => {
            Err("this camera reports that pixel masks are unsupported".into())
        }
    }
}

fn hot_pixel_calibration_record(
    application: HotPixelMaskApplication,
    configuration_request_id: u64,
    session_generation: u64,
    requested_generation: u64,
    requested_mask: &[u64],
) -> Result<HotPixelCalibrationRecord, String> {
    let report = application.pre_mask_report;
    if report.generation == 0 {
        return Err("the pre-mask baseline report has no generation".into());
    }
    if report.status != capture_protocol::wire::HotPixelBaselineStatus::Completed {
        return Err("hot-pixel calibration requires a completed pre-mask baseline".into());
    }
    let profile = hot_pixel_active_profile(report.profile)?;
    if profile.mask.sensor_width != report.sensor_width
        || profile.mask.sensor_height != report.sensor_height
    {
        return Err("hot-pixel calibration report geometry does not match its mask profile".into());
    }
    if application.selected_slots.is_empty() {
        return Err("hot-pixel calibration requires at least one selected slot".into());
    }
    if application.selected_slots.len() > profile.mask.maximum_entries {
        return Err(format!(
            "hot-pixel calibration selected more than {} slots",
            profile.mask.maximum_entries
        ));
    }
    if requested_mask.len() != profile.mask.word_count
        || requested_mask != application.applied_mask_words.as_slice()
    {
        return Err("hot-pixel calibration mask words do not match the submitted mask".into());
    }
    let mut occupied = vec![false; profile.mask.maximum_entries];
    let mut coordinates = Vec::with_capacity(application.selected_slots.len());
    for selected in &application.selected_slots {
        let slot = selected.slot;
        if slot >= profile.mask.maximum_entries || occupied[slot] {
            return Err("hot-pixel calibration slot index is invalid or repeated".into());
        }
        if u32::from(selected.x) >= profile.mask.sensor_width
            || u32::from(selected.y) >= profile.mask.sensor_height
        {
            return Err("hot-pixel calibration slot lies outside the sensor".into());
        }
        if coordinates.contains(&(selected.x, selected.y)) {
            return Err("hot-pixel calibration selected a pixel more than once".into());
        }
        if !report
            .candidates
            .iter()
            .any(|candidate| candidate.x == selected.x && candidate.y == selected.y)
        {
            return Err("hot-pixel calibration selected a pixel absent from the baseline".into());
        }
        if profile
            .mask
            .read_entry(&application.applied_mask_words, slot)
            != profile.mask.pixel_code(selected.x, selected.y)
        {
            return Err("hot-pixel calibration slot does not match the applied mask word".into());
        }
        occupied[slot] = true;
        coordinates.push((selected.x, selected.y));
    }
    for (slot, occupied) in occupied
        .iter()
        .enumerate()
        .take(profile.mask.maximum_entries)
    {
        if !*occupied
            && profile
                .mask
                .read_entry(&application.applied_mask_words, slot)
                != Some(0)
        {
            return Err("hot-pixel calibration left an unselected mask slot occupied".into());
        }
    }
    Ok(HotPixelCalibrationRecord {
        configuration_request_id,
        applied_session_generation: session_generation,
        reopened_session_generation: None,
        verification_floor_generation: report.generation.max(requested_generation),
        pre_mask_generation: report.generation,
        pre_mask_report: report,
        selected_slots: application.selected_slots,
        applied_mask_words: application.applied_mask_words,
    })
}

fn active_hot_pixel_mask(snapshot: &Snapshot) -> Option<&[u64]> {
    snapshot
        .acknowledged_configuration
        .as_ref()
        .map(|configuration| configuration.pixel_mask.as_slice())
        .or_else(|| {
            snapshot
                .configuration_state
                .as_ref()
                .and_then(|state| state.applied.as_ref())
                .map(|configuration| configuration.pixel_mask.as_slice())
        })
}

fn attach_hot_pixel_calibration_verification(
    snapshot: &mut Snapshot,
    report: &HotPixelBaselineReport,
) -> bool {
    let active_session_generation = snapshot
        .configuration_state
        .as_ref()
        .map(|state| state.session_generation);
    let active_mask = active_hot_pixel_mask(snapshot).map(|mask| mask.to_vec());
    let requested_generation = snapshot.hot_pixel.requested_generation();
    snapshot.hot_pixel_calibration.attach_post_mask_report(
        report,
        active_session_generation,
        active_mask.as_deref(),
        requested_generation,
    )
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub phase: Phase,
    pub completion_reason: Option<CompletionReason>,
    pub message: String,
    pub elapsed: Duration,
    pub output_bytes: u64,
    pub event_rate: Option<f64>,
    pub frame: Option<Arc<PreviewFrame>>,
    pub total_events: u64,
    pub stderr: String,
    pub session_errors: Vec<SessionDiagnostic>,
    pub diagnostics: Option<Diagnostics>,
    pub source: Option<capture_protocol::Source>,
    pub camera_ready: bool,
    pub device_capabilities: Option<Evk4DeviceCapabilities>,
    pub configuration_state: Option<ConfigurationState>,
    pub acknowledged_configuration: Option<configuration::DeviceSensorConfiguration>,
    pub configuration_error: Option<String>,
    pub pending_configuration_request: Option<(u64, u64)>,
    pub pending_camera_reopen: bool,
    pub control_delivery_failure: Option<ControlDeliveryFailure>,
    pub replay_analysis_ready: Option<ReplayAnalysisReady>,
    pub hot_pixel: HotPixelBaselineState,
    pub hot_pixel_calibration: HotPixelCalibrationState,
    pub recording_context: RecordingContext,
    pub recording_context_locked: bool,
    pub recorded_context: Option<RecordingContext>,
    pub recorded_context_path: Option<String>,
    pub piezo_frame: Option<Arc<crate::piezo_graph::PiezoSignalFrame>>,
}
impl Default for Snapshot {
    fn default() -> Self {
        Self {
            phase: Phase::Idle,
            completion_reason: None,
            message: "Idle".into(),
            elapsed: Duration::ZERO,
            output_bytes: 0,
            event_rate: None,
            frame: None,
            total_events: 0,
            stderr: String::new(),
            session_errors: Vec::new(),
            diagnostics: None,
            source: None,
            camera_ready: false,
            device_capabilities: None,
            configuration_state: None,
            acknowledged_configuration: None,
            configuration_error: None,
            pending_configuration_request: None,
            pending_camera_reopen: false,
            control_delivery_failure: None,
            replay_analysis_ready: None,
            hot_pixel: HotPixelBaselineState::default(),
            hot_pixel_calibration: HotPixelCalibrationState::default(),
            recording_context: RecordingContext::default(),
            recording_context_locked: false,
            recorded_context: None,
            recorded_context_path: None,
            piezo_frame: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BenchDesired {
    Off,
    On,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BenchRecordingPhase {
    Standby,
    DarkenedForRecording,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PersistedCapture {
    NotYetSynced,
    Empty,
    Present(native_instruments::CapturedDisplaySettings),
}

impl PersistedCapture {
    fn from_captures(captured: native_instruments::CapturedDisplaySettings) -> Self {
        if captured.any() {
            PersistedCapture::Present(captured)
        } else {
            PersistedCapture::Empty
        }
    }

    fn captures(self) -> native_instruments::CapturedDisplaySettings {
        match self {
            PersistedCapture::Present(captured) => captured,
            PersistedCapture::NotYetSynced | PersistedCapture::Empty => {
                native_instruments::CapturedDisplaySettings::default()
            }
        }
    }

    fn is_present(self) -> bool {
        matches!(self, PersistedCapture::Present(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BenchEffect {
    SpawnStart,
    SetDisplaysOff,
    SetDisplaysOn,
    SeedCaptures(native_instruments::CapturedDisplaySettings),
    ReconcileDisplaysOff,
    ReconcileDisplaysOn,
    PersistCaptures(native_instruments::CapturedDisplaySettings),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct BenchTransitionEffects {
    steps: Vec<BenchEffect>,
}

impl BenchTransitionEffects {
    fn none() -> Self {
        BenchTransitionEffects::default()
    }

    fn one(effect: BenchEffect) -> Self {
        BenchTransitionEffects {
            steps: vec![effect],
        }
    }

    fn many(steps: Vec<BenchEffect>) -> Self {
        BenchTransitionEffects { steps }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BenchTransitionError {
    state: &'static str,
    event: &'static str,
}

impl Display for BenchTransitionError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "invalid bench lifecycle transition: {} while {}",
            self.event, self.state
        )
    }
}

impl std::error::Error for BenchTransitionError {}

enum BenchEvent {
    SetDesired(BenchDesired),
    StartSpawned,
    StartInstalled(native_instruments::BenchInstruments),
    StartFailed(String),
    RecordingStarted,
    RecordingFinished,
    RecordingFinishedUndarkened,
    CapturesChanged(native_instruments::CapturedDisplaySettings),
    PersistedWriteCompleted(native_instruments::CapturedDisplaySettings),
    PersistWriteFailed(String),
    CommandFailed(String),
    CommandCompleted,
}

impl BenchEvent {
    fn name(&self) -> &'static str {
        match self {
            BenchEvent::SetDesired(BenchDesired::Off) => "set-desired-off",
            BenchEvent::SetDesired(BenchDesired::On) => "set-desired-on",
            BenchEvent::StartSpawned => "start-spawned",
            BenchEvent::StartInstalled(_) => "start-installed",
            BenchEvent::StartFailed(_) => "start-failed",
            BenchEvent::RecordingStarted => "recording-started",
            BenchEvent::RecordingFinished => "recording-finished",
            BenchEvent::RecordingFinishedUndarkened => "recording-finished-undarkened",
            BenchEvent::CapturesChanged(_) => "captures-changed",
            BenchEvent::PersistedWriteCompleted(_) => "persisted-write-completed",
            BenchEvent::PersistWriteFailed(_) => "persist-write-failed",
            BenchEvent::CommandFailed(_) => "command-failed",
            BenchEvent::CommandCompleted => "command-completed",
        }
    }
}

enum BenchLifecycle {
    Stopped {
        persisted: PersistedCapture,
    },
    Starting {
        desired: BenchDesired,
        persisted: PersistedCapture,
    },
    Active {
        handle: native_instruments::BenchInstruments,
        desired: BenchDesired,
        recording: BenchRecordingPhase,
        persisted: PersistedCapture,
        last_failure: Option<String>,
    },
    Failed {
        message: String,
        desired: BenchDesired,
        persisted: PersistedCapture,
    },
}

impl BenchLifecycle {
    fn desired(&self) -> BenchDesired {
        match self {
            BenchLifecycle::Stopped { .. } => BenchDesired::Off,
            BenchLifecycle::Starting { desired, .. }
            | BenchLifecycle::Active { desired, .. }
            | BenchLifecycle::Failed { desired, .. } => *desired,
        }
    }

    fn persisted(&self) -> PersistedCapture {
        match self {
            BenchLifecycle::Stopped { persisted }
            | BenchLifecycle::Starting { persisted, .. }
            | BenchLifecycle::Active { persisted, .. }
            | BenchLifecycle::Failed { persisted, .. } => *persisted,
        }
    }

    fn state_name(&self) -> &'static str {
        match self {
            BenchLifecycle::Stopped { .. } => "stopped",
            BenchLifecycle::Starting { .. } => "starting",
            BenchLifecycle::Active { .. } => "active",
            BenchLifecycle::Failed { .. } => "failed",
        }
    }

    fn transition(
        &mut self,
        event: BenchEvent,
    ) -> Result<BenchTransitionEffects, BenchTransitionError> {
        let state_name = self.state_name();
        let event_name = event.name();
        let invalid = || BenchTransitionError {
            state: state_name,
            event: event_name,
        };
        match event {
            BenchEvent::SetDesired(desired) => match self {
                BenchLifecycle::Stopped { persisted } => {
                    let persisted = *persisted;
                    match desired {
                        BenchDesired::On => {
                            *self = BenchLifecycle::Starting {
                                desired: BenchDesired::On,
                                persisted,
                            };
                            Ok(BenchTransitionEffects::one(BenchEffect::SpawnStart))
                        }
                        BenchDesired::Off => {
                            if persisted.is_present() {
                                *self = BenchLifecycle::Starting {
                                    desired: BenchDesired::Off,
                                    persisted,
                                };
                                Ok(BenchTransitionEffects::one(BenchEffect::SpawnStart))
                            } else {
                                Ok(BenchTransitionEffects::none())
                            }
                        }
                    }
                }
                BenchLifecycle::Starting {
                    desired: current, ..
                } => {
                    *current = desired;
                    Ok(BenchTransitionEffects::none())
                }
                BenchLifecycle::Active {
                    desired: current,
                    last_failure,
                    ..
                } => {
                    let previous = *current;
                    *current = desired;
                    *last_failure = None;
                    Ok(BenchTransitionEffects::one(match (previous, desired) {
                        (BenchDesired::Off, BenchDesired::On) => BenchEffect::SetDisplaysOff,
                        (BenchDesired::On, BenchDesired::On) => BenchEffect::ReconcileDisplaysOff,
                        (BenchDesired::On, BenchDesired::Off) => BenchEffect::SetDisplaysOn,
                        (BenchDesired::Off, BenchDesired::Off) => BenchEffect::ReconcileDisplaysOn,
                    }))
                }
                BenchLifecycle::Failed { .. } => {
                    let persisted = self.persisted();
                    match desired {
                        BenchDesired::On => {
                            *self = BenchLifecycle::Starting {
                                desired: BenchDesired::On,
                                persisted,
                            };
                            Ok(BenchTransitionEffects::one(BenchEffect::SpawnStart))
                        }
                        BenchDesired::Off => {
                            *self = BenchLifecycle::Stopped { persisted };
                            Ok(BenchTransitionEffects::none())
                        }
                    }
                }
            },
            BenchEvent::StartSpawned => match self {
                BenchLifecycle::Starting { .. } => Ok(BenchTransitionEffects::none()),
                _ => Err(invalid()),
            },
            BenchEvent::StartInstalled(handle) => match self {
                BenchLifecycle::Starting { desired, persisted } => {
                    let desired = *desired;
                    let persisted = *persisted;
                    let mut steps = Vec::new();
                    if let PersistedCapture::Present(captured) = persisted {
                        steps.push(BenchEffect::SeedCaptures(captured));
                    }
                    match desired {
                        BenchDesired::On => steps.push(BenchEffect::SetDisplaysOff),
                        BenchDesired::Off => {
                            if persisted.is_present() {
                                steps.push(BenchEffect::SetDisplaysOn);
                            }
                        }
                    }
                    *self = BenchLifecycle::Active {
                        handle,
                        desired,
                        recording: BenchRecordingPhase::Standby,
                        persisted,
                        last_failure: None,
                    };
                    Ok(BenchTransitionEffects::many(steps))
                }
                _ => Err(invalid()),
            },
            BenchEvent::StartFailed(message) => match self {
                BenchLifecycle::Starting { desired, persisted } => {
                    let desired = *desired;
                    let persisted = *persisted;
                    *self = BenchLifecycle::Failed {
                        message,
                        desired,
                        persisted,
                    };
                    Ok(BenchTransitionEffects::none())
                }
                BenchLifecycle::Failed {
                    message: current, ..
                } => {
                    *current = message;
                    Ok(BenchTransitionEffects::none())
                }
                _ => Err(invalid()),
            },
            BenchEvent::RecordingStarted => match self {
                BenchLifecycle::Active {
                    desired, recording, ..
                } if *desired == BenchDesired::On && *recording == BenchRecordingPhase::Standby => {
                    *recording = BenchRecordingPhase::DarkenedForRecording;
                    Ok(BenchTransitionEffects::none())
                }
                _ => Err(invalid()),
            },
            BenchEvent::RecordingFinished => match self {
                BenchLifecycle::Active {
                    desired, recording, ..
                } if *recording == BenchRecordingPhase::DarkenedForRecording => {
                    let desired = *desired;
                    *recording = BenchRecordingPhase::Standby;
                    Ok(if desired == BenchDesired::On {
                        BenchTransitionEffects::one(BenchEffect::SetDisplaysOn)
                    } else {
                        BenchTransitionEffects::none()
                    })
                }
                _ => Err(invalid()),
            },
            BenchEvent::RecordingFinishedUndarkened => match self {
                BenchLifecycle::Active {
                    desired, recording, ..
                } if *desired == BenchDesired::On && *recording == BenchRecordingPhase::Standby => {
                    Ok(BenchTransitionEffects::one(BenchEffect::SetDisplaysOn))
                }
                _ => Err(invalid()),
            },
            BenchEvent::CapturesChanged(captured) => {
                let persisted = self.persisted();
                match persisted {
                    PersistedCapture::Present(previous) if previous == captured => {
                        Ok(BenchTransitionEffects::none())
                    }
                    PersistedCapture::Empty if !captured.any() => {
                        Ok(BenchTransitionEffects::none())
                    }
                    _ => Ok(BenchTransitionEffects::one(BenchEffect::PersistCaptures(
                        captured,
                    ))),
                }
            }
            BenchEvent::PersistedWriteCompleted(captured) => {
                let next = PersistedCapture::from_captures(captured);
                match self {
                    BenchLifecycle::Stopped { persisted }
                    | BenchLifecycle::Starting { persisted, .. }
                    | BenchLifecycle::Active { persisted, .. }
                    | BenchLifecycle::Failed { persisted, .. } => {
                        *persisted = next;
                    }
                }
                Ok(BenchTransitionEffects::none())
            }
            BenchEvent::PersistWriteFailed(message) | BenchEvent::CommandFailed(message) => {
                match self {
                    BenchLifecycle::Active { last_failure, .. } => {
                        *last_failure = Some(message);
                        Ok(BenchTransitionEffects::none())
                    }
                    BenchLifecycle::Starting { desired, persisted } => {
                        let desired = *desired;
                        let persisted = *persisted;
                        *self = BenchLifecycle::Failed {
                            message,
                            desired,
                            persisted,
                        };
                        Ok(BenchTransitionEffects::none())
                    }
                    BenchLifecycle::Stopped { persisted } => {
                        let persisted = *persisted;
                        *self = BenchLifecycle::Failed {
                            message,
                            desired: BenchDesired::Off,
                            persisted,
                        };
                        Ok(BenchTransitionEffects::none())
                    }
                    BenchLifecycle::Failed {
                        message: current, ..
                    } => {
                        *current = message;
                        Ok(BenchTransitionEffects::none())
                    }
                }
            }
            BenchEvent::CommandCompleted => {
                if let BenchLifecycle::Active { last_failure, .. } = self {
                    *last_failure = None;
                }
                Ok(BenchTransitionEffects::none())
            }
        }
    }
}

#[derive(Clone)]
pub struct Supervisor {
    inner: Arc<Mutex<Snapshot>>,
    control: Arc<Mutex<Option<SyncSender<Control>>>>,
    notifications: Arc<NotificationRegistry>,
    event_latch: Arc<Mutex<Option<Arc<EventLatch>>>>,
    replay_analysis_events: Arc<Mutex<VecDeque<ReplayAnalysisEvent>>>,
    replay_request_state: Arc<Mutex<ReplayRequestState>>,
    calibrated_recording: Arc<Mutex<CalibratedRecordingState>>,
    calibrated_recording_advancing: Arc<AtomicBool>,
    bench_lifecycle: Arc<Mutex<BenchLifecycle>>,
    bench_updates: Arc<Mutex<Option<Receiver<native_instruments::BenchInstrumentsUpdate>>>>,
    bench_state_path: PathBuf,
}

#[derive(Default)]
struct ReplayRequestState {
    generation: u64,
    last_request_id: u64,
    pending: Option<(u64, u64, bool)>,
}

#[derive(Default)]
struct SignalState {
    generation: u64,
    closed: bool,
    wakers: HashMap<u64, Waker>,
}

#[derive(Default)]
struct SnapshotSignal {
    state: Mutex<SignalState>,
    #[cfg(test)]
    changed: Condvar,
    next_waiter: AtomicU64,
}

impl SnapshotSignal {
    fn notify(&self) {
        let wakers = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.closed {
                return;
            }
            state.generation = state.generation.wrapping_add(1);
            std::mem::take(&mut state.wakers)
                .into_values()
                .collect::<Vec<_>>()
        };
        #[cfg(test)]
        self.changed.notify_all();
        for waker in wakers {
            waker.wake();
        }
    }

    #[cfg(test)]
    fn wait_timeout(&self, cursor: &AtomicU64, timeout: Duration) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let generation = cursor.load(Ordering::Relaxed);
        if state.generation == generation && !state.closed {
            let (next, _) = self
                .changed
                .wait_timeout_while(state, timeout, |state| {
                    state.generation == generation && !state.closed
                })
                .expect("snapshot signal poisoned");
            state = next;
        }
        if state.closed || state.generation == generation {
            return false;
        }
        cursor.store(state.generation, Ordering::Relaxed);
        true
    }

    fn cancel(&self) {
        let wakers = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.closed = true;
            std::mem::take(&mut state.wakers)
                .into_values()
                .collect::<Vec<_>>()
        };
        #[cfg(test)]
        self.changed.notify_all();
        for waker in wakers {
            waker.wake();
        }
    }

    fn remove_waiter(&self, waiter: u64) {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .wakers
            .remove(&waiter);
    }
}

#[derive(Default)]
pub(crate) struct NotificationRegistry {
    signals: Mutex<Vec<Weak<SnapshotSignal>>>,
}

impl NotificationRegistry {
    fn prune(&self) {
        self.signals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|signal| signal.strong_count() > 0);
    }

    fn remove(&self, signal: &Arc<SnapshotSignal>) {
        let signal_pointer = Arc::as_ptr(signal);
        self.signals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|candidate| {
                candidate.as_ptr() != signal_pointer && candidate.strong_count() > 0
            });
    }

    pub(crate) fn subscribe(self: &Arc<Self>) -> SnapshotSubscription {
        self.prune();
        let signal = Arc::new(SnapshotSignal::default());
        let cursor = Arc::new(AtomicU64::new(0));
        self.signals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(Arc::downgrade(&signal));
        signal.notify();
        SnapshotSubscription {
            signal,
            cursor,
            registry: Arc::downgrade(self),
        }
    }

    pub(crate) fn notify(&self) {
        let signals = {
            let mut signals = self
                .signals
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            signals.retain(|signal| signal.strong_count() > 0);
            signals.iter().filter_map(Weak::upgrade).collect::<Vec<_>>()
        };
        for signal in signals {
            signal.notify();
        }
    }
}

pub struct SnapshotSubscription {
    signal: Arc<SnapshotSignal>,
    cursor: Arc<AtomicU64>,
    registry: Weak<NotificationRegistry>,
}

impl SnapshotSubscription {
    pub fn changed(&self) -> impl Future<Output = bool> + '_ {
        SnapshotChanged {
            subscription: self,
            observed: self.cursor.load(Ordering::Relaxed),
            waiter: self.signal.next_waiter.fetch_add(1, Ordering::Relaxed),
            complete: false,
        }
    }

    #[cfg(test)]
    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        self.signal.wait_timeout(&self.cursor, timeout)
    }
}

impl Clone for SnapshotSubscription {
    fn clone(&self) -> Self {
        let cursor = Arc::new(AtomicU64::new(self.cursor.load(Ordering::Relaxed)));
        Self {
            signal: Arc::clone(&self.signal),
            cursor,
            registry: self.registry.clone(),
        }
    }
}

impl Drop for SnapshotSubscription {
    fn drop(&mut self) {
        if Arc::strong_count(&self.signal) == 1 {
            self.signal.cancel();
            if let Some(registry) = self.registry.upgrade() {
                registry.remove(&self.signal);
            }
        }
    }
}

struct SnapshotChanged<'a> {
    subscription: &'a SnapshotSubscription,
    observed: u64,
    waiter: u64,
    complete: bool,
}

impl Future for SnapshotChanged<'_> {
    type Output = bool;

    fn poll(self: Pin<&mut Self>, context: &mut TaskContext<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let signal = &this.subscription.signal;
        let mut state = signal
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.closed {
            state.wakers.remove(&this.waiter);
            this.complete = true;
            return Poll::Ready(false);
        }
        let generation = state.generation;
        if generation != this.observed {
            this.observed = generation;
            this.subscription
                .cursor
                .store(generation, Ordering::Relaxed);
            state.wakers.remove(&this.waiter);
            this.complete = true;
            return Poll::Ready(true);
        }
        match state.wakers.get_mut(&this.waiter) {
            Some(waker) if waker.will_wake(context.waker()) => {}
            Some(waker) => *waker = context.waker().clone(),
            None => {
                state.wakers.insert(this.waiter, context.waker().clone());
            }
        }
        Poll::Pending
    }
}

impl Drop for SnapshotChanged<'_> {
    fn drop(&mut self) {
        if !self.complete {
            self.subscription.signal.remove_waiter(self.waiter);
        }
    }
}

#[derive(Clone, Copy)]
enum WakeReason {
    StdoutState = 1,
    StdoutEof = 2,
    Stderr = 4,
    StderrEof = 8,
    Control = 16,
    ChildExit = 32,
    Shutdown = 64,
    StopWatchdog = 128,
}

#[derive(Default)]
struct WakeState {
    pending: u16,
}

#[derive(Default)]
struct EventLatch {
    state: Mutex<WakeState>,
    changed: Condvar,
}

impl EventLatch {
    fn signal(&self, reason: WakeReason) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.pending |= reason as u16;
        self.changed.notify_one();
    }

    fn wait(&self, timeout: Option<Duration>) -> Option<u16> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.pending == 0 {
            state = match timeout {
                Some(timeout) => {
                    let (state, result) = self
                        .changed
                        .wait_timeout_while(state, timeout, |state| state.pending == 0)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if result.timed_out() && state.pending == 0 {
                        return None;
                    }
                    state
                }
                None => self
                    .changed
                    .wait_while(state, |state| state.pending == 0)
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            };
        }
        let reasons = std::mem::take(&mut state.pending);
        Some(reasons)
    }
}

impl WakeReason {
    fn present(self, reasons: u16) -> bool {
        reasons & self as u16 != 0
    }
}

pub(crate) enum Control {
    Stop,
    Command(UiCommand, String, u32),
    StartRecording(Vec<u8>),
    Configuration(Vec<u8>, u64, u64),
    ReplayAnalysis(Vec<u8>, u64, u64),
    ReplayExportCancel(Vec<u8>, u64, u64),
    HotPixelBaseline(Vec<u8>, u64),
}

#[derive(Clone, Debug)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub output: PathBuf,
    pub telemetry: bool,
}

impl Supervisor {
    pub fn new() -> Self {
        let bench_state_path = bench_display_state_path();
        let seeded = read_bench_captures(&bench_state_path);
        let persisted = if seeded.any() {
            PersistedCapture::Present(seeded)
        } else if bench_state_path.exists() {
            PersistedCapture::Empty
        } else {
            PersistedCapture::NotYetSynced
        };
        Self {
            inner: Arc::new(Mutex::new(Snapshot::default())),
            control: Arc::new(Mutex::new(None)),
            notifications: Arc::new(NotificationRegistry::default()),
            event_latch: Arc::new(Mutex::new(None)),
            replay_analysis_events: Arc::new(Mutex::new(VecDeque::new())),
            replay_request_state: Arc::new(Mutex::new(ReplayRequestState::default())),
            calibrated_recording: Arc::new(Mutex::new(CalibratedRecordingState::default())),
            calibrated_recording_advancing: Arc::new(AtomicBool::new(false)),
            bench_lifecycle: Arc::new(Mutex::new(BenchLifecycle::Stopped { persisted })),
            bench_updates: Arc::new(Mutex::new(None)),
            bench_state_path,
        }
    }

    pub fn subscribe(&self) -> SnapshotSubscription {
        self.notifications.subscribe()
    }

    pub fn snapshot(&self) -> Snapshot {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn bench_displays_required(&self) -> bool {
        let lifecycle = self
            .bench_lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        lifecycle.desired() == BenchDesired::On
    }

    fn bench_shared(&self) -> BenchSharedArcs {
        BenchSharedArcs {
            lifecycle: Arc::clone(&self.bench_lifecycle),
            state_path: self.bench_state_path.clone(),
        }
    }

    fn bench_record_event(&self, event: BenchEvent) {
        self.bench_shared()
            .record_bench_event(event, &self.notifications);
    }

    pub fn bench_state(&self) -> native_instruments::BenchInstrumentsUpdate {
        let mut received_update = false;
        if let Ok(mut receiver) = self.bench_updates.try_lock()
            && let Some(receiver) = receiver.as_mut()
        {
            while receiver.try_recv().is_ok() {
                received_update = true;
            }
        }
        let state = {
            let lifecycle = self
                .bench_lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match &*lifecycle {
                BenchLifecycle::Active {
                    handle,
                    last_failure,
                    ..
                } => {
                    let mut state = handle.state();
                    if let Some(message) = last_failure {
                        if state.wavegen_display
                            == native_instruments::InstrumentDisplayState::Unknown
                        {
                            state.wavegen_display =
                                native_instruments::InstrumentDisplayState::Failed {
                                    message: message.clone(),
                                };
                        }
                        if state.scope_display
                            == native_instruments::InstrumentDisplayState::Unknown
                        {
                            state.scope_display =
                                native_instruments::InstrumentDisplayState::Failed {
                                    message: message.clone(),
                                };
                        }
                    }
                    state
                }
                BenchLifecycle::Starting { persisted, .. } => Self::bench_failed_update(
                    "bench instruments are starting",
                    persisted.captures(),
                ),
                BenchLifecycle::Failed {
                    message, persisted, ..
                } => Self::bench_failed_update(message, persisted.captures()),
                BenchLifecycle::Stopped { persisted } => {
                    native_instruments::BenchInstrumentsUpdate {
                        captured: persisted.captures(),
                        ..native_instruments::BenchInstrumentsUpdate::default()
                    }
                }
            }
        };
        if received_update {
            self.notifications.notify();
        }
        state
    }

    fn bench_failed_update(
        message: &str,
        captured: native_instruments::CapturedDisplaySettings,
    ) -> native_instruments::BenchInstrumentsUpdate {
        native_instruments::BenchInstrumentsUpdate {
            wavegen_display: native_instruments::InstrumentDisplayState::Failed {
                message: message.to_owned(),
            },
            scope_display: native_instruments::InstrumentDisplayState::Failed {
                message: message.to_owned(),
            },
            updated_unix_ms: native_instruments::now_unix_ms(),
            captured,
            ..native_instruments::BenchInstrumentsUpdate::default()
        }
    }

    #[cfg(test)]
    fn sync_persisted_bench_captures(&self, captured: native_instruments::CapturedDisplaySettings) {
        self.bench_record_event(BenchEvent::CapturesChanged(captured));
    }

    pub fn set_bench_displays_required(&self, required: bool) {
        let before = self.bench_displays_required();
        let desired = if required {
            BenchDesired::On
        } else {
            BenchDesired::Off
        };
        self.bench_record_event(BenchEvent::SetDesired(desired));
        if self.bench_displays_required() != before {
            self.notifications.notify();
        }
    }

    #[cfg(test)]
    pub(crate) fn restore_bench_displays_after_recording(&self) {
        restore_bench_displays(&self.bench_shared(), &self.notifications);
    }

    fn ensure_bench_instruments_started(&self) {
        self.bench_record_event(BenchEvent::SetDesired(BenchDesired::On));
    }

    #[cfg(test)]
    pub(crate) fn install_test_bench_instruments(
        &self,
        instruments: native_instruments::BenchInstruments,
        receiver: Receiver<native_instruments::BenchInstrumentsUpdate>,
    ) {
        let shared = self.bench_shared();
        match shared.apply(BenchEvent::SetDesired(BenchDesired::On)) {
            Ok(_) => {}
            Err(error) => panic!("test bench install desired transition failed: {error}"),
        }
        let effects = match shared.apply(BenchEvent::StartInstalled(instruments)) {
            Ok(effects) => effects,
            Err(error) => panic!("test bench install transition failed: {error}"),
        };
        *self
            .bench_updates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(receiver);
        shared.execute(effects, &self.notifications);
    }

    #[cfg(test)]
    pub(crate) fn install_test_control_channel(&self, snapshot: Snapshot) -> Receiver<Control> {
        let (sender, receiver) = mpsc::sync_channel(8);
        *self
            .control
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(sender);
        *self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = snapshot;
        self.notifications.notify();
        receiver
    }

    #[cfg(test)]
    pub(crate) fn accept_worker_configuration_state_for_test(
        &self,
        state: ConfigurationState,
    ) -> Result<(), String> {
        let mut snapshot = self.inner.lock().map_err(|_| "snapshot mutex poisoned")?;
        accept_configuration_state(&mut snapshot, state)?;
        drop(snapshot);
        self.notifications.notify();
        Ok(())
    }

    #[cfg(test)]
    pub fn start(&self, launch: Launch) -> Result<(), String> {
        self.start_source(launch, None)
    }

    pub fn start_source(
        &self,
        launch: Launch,
        source: Option<capture_protocol::Source>,
    ) -> Result<(), String> {
        let mut s = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(s.phase, Phase::Starting | Phase::Running | Phase::Stopping) {
            return Err("capture already active".into());
        }
        *s = Snapshot {
            phase: Phase::Starting,
            message: "Starting…".into(),
            source,
            recording_context: s.recording_context.clone(),
            recorded_context: s.recorded_context.clone(),
            recorded_context_path: s.recorded_context_path.clone(),
            ..Snapshot::default()
        };
        drop(s);
        self.replay_analysis_events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        *self
            .replay_request_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = ReplayRequestState::default();
        *self
            .calibrated_recording
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = CalibratedRecordingState::default();
        self.notifications.notify();
        let inner = Arc::clone(&self.inner);
        let (control, control_rx) = mpsc::sync_channel(8);
        *self
            .control
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(control);
        let notifications = Arc::clone(&self.notifications);
        let replay_analysis_events = Arc::clone(&self.replay_analysis_events);
        let event_latch = Arc::new(EventLatch::default());
        *self
            .event_latch
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::clone(&event_latch));
        let bench = self.bench_shared();
        let worker = thread::Builder::new()
            .name("capture-supervisor".into())
            .spawn(move || {
                run_worker(
                    launch,
                    inner,
                    control_rx,
                    notifications,
                    event_latch,
                    replay_analysis_events,
                    bench,
                )
            });
        match worker {
            Ok(_) => Ok(()),
            Err(e) => {
                let mut snapshot = self
                    .inner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                snapshot.phase = Phase::Error;
                snapshot.message = format!("Could not start supervisor: {e}");
                self.notifications.notify();
                *self
                    .control
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
                Err(e.to_string())
            }
        }
    }

    pub fn submit_configuration_state(&self, state: ConfigurationState) -> Result<(), String> {
        self.submit_configuration_state_with_reopen(state, false)
    }

    pub fn submit_camera_reopen_state(&self, state: ConfigurationState) -> Result<(), String> {
        self.submit_configuration_state_with_reopen(state, true)
    }

    fn submit_camera_reopen_state_with_id(&self, state: ConfigurationState) -> Result<u64, String> {
        self.submit_configuration_state_with_calibration(state, true, None)
    }

    pub fn submit_hot_pixel_mask_application(
        &self,
        state: ConfigurationState,
        application: HotPixelMaskApplication,
    ) -> Result<u64, String> {
        self.submit_configuration_state_with_calibration(state, false, Some(application))
    }

    fn submit_configuration_state_with_reopen(
        &self,
        state: ConfigurationState,
        reopen: bool,
    ) -> Result<(), String> {
        self.submit_configuration_state_with_calibration(state, reopen, None)
            .map(|_| ())
    }

    fn submit_configuration_state_with_calibration(
        &self,
        mut state: ConfigurationState,
        reopen: bool,
        application: Option<HotPixelMaskApplication>,
    ) -> Result<u64, String> {
        let snapshot = self.snapshot();
        if snapshot.pending_configuration_request.is_some() {
            return Err("a camera configuration request is already pending".into());
        }
        let current = snapshot
            .configuration_state
            .as_ref()
            .ok_or_else(|| "physical camera controls require a ready, active camera".to_owned())?;
        if state.session_generation != current.session_generation {
            return Err("configuration session generation is stale".into());
        }
        if state.transport != current.transport {
            return Err("host transport changes require reopening the capture".into());
        }
        let previous_request_failed = current.request_id > current.acknowledged_request_id
            && matches!(
                current.apply_status,
                capture_protocol::wire::ApplyStatus::Rejected
                    | capture_protocol::wire::ApplyStatus::Failed
            );
        let retrying_previous_request = previous_request_failed
            && state.requested == current.requested
            && state.visualization == current.visualization;
        let retry_baseline = if previous_request_failed
            && (state.requested != current.requested || retrying_previous_request)
        {
            Some(
                snapshot
                    .acknowledged_configuration
                    .as_ref()
                    .ok_or_else(|| {
                        "the last acknowledged camera configuration is unavailable for retry"
                            .to_owned()
                    })?,
            )
        } else {
            None
        };
        let change_baseline = retry_baseline.unwrap_or(&current.requested);
        let sensor_changed = state.requested != *change_baseline;
        if snapshot.source != Some(capture_protocol::Source::Camera) && (sensor_changed || reopen) {
            return Err("physical camera controls require a ready, active camera; sensor configuration is unavailable for replay and synthetic sources".into());
        }
        if snapshot.source == Some(capture_protocol::Source::Camera)
            && (!snapshot.camera_ready || snapshot.phase != Phase::Running)
        {
            return Err("physical camera controls require a ready, active camera".into());
        }
        if (sensor_changed || reopen) && recording_locked(&snapshot) {
            return Err("trial-sensitive camera controls are locked during recording".into());
        }
        state.recording = current.recording.clone();
        if reopen {
            configuration::validate_reopen_sensor_configuration(
                change_baseline,
                &state.requested,
                snapshot
                    .device_capabilities
                    .as_ref()
                    .ok_or_else(|| "camera capabilities are not available".to_owned())?,
            )
            .map_err(|error| format!("invalid camera reopen configuration: {error:?}"))?;
        } else if sensor_changed {
            validate_live_sensor_changes(
                change_baseline,
                &state.requested,
                snapshot.device_capabilities.as_ref(),
            )?;
        }
        state.request_id = current.request_id.saturating_add(1).max(1);
        state.acknowledged_request_id = current.acknowledged_request_id;
        state.current = current.current.clone();
        state.current_origin = current.current_origin;
        state.applied = current.applied.clone();
        state.applied_origin = current.applied_origin;
        state.readback_mode = current.readback_mode;
        state.apply_status = capture_protocol::wire::ApplyStatus::Pending;
        state.error = None;
        configuration::validate_configuration_state(
            &state,
            Some(current.session_generation),
            Some(current.request_id),
            None,
        )
        .map_err(|error| format!("invalid camera configuration: {error:?}"))?;
        let calibration_record = application
            .map(|application| {
                hot_pixel_calibration_record(
                    application,
                    state.request_id,
                    state.session_generation,
                    snapshot.hot_pixel.requested_generation(),
                    &state.requested.pixel_mask,
                )
            })
            .transpose()?;
        let mut outbound = state.clone();
        outbound.acknowledged_request_id = 0;
        let bytes = if reopen {
            configuration::encode_camera_reconnect_request(&outbound)
        } else {
            configuration::encode_configuration_state(&outbound)
        }
        .map_err(|error| format!("could not encode camera configuration: {error:?}"))?;
        let request = (state.session_generation, state.request_id);
        let sender = self
            .control
            .lock()
            .map_err(|_| "capture control is busy".to_owned())?
            .clone()
            .ok_or_else(|| "capture is not active".to_owned())?;
        let mut active = self
            .inner
            .lock()
            .map_err(|_| "capture state is unavailable".to_owned())?;
        if active.pending_configuration_request.is_some()
            || active.configuration_state.as_ref() != Some(current)
            || active.source != snapshot.source
        {
            return Err("configuration changed before the request could be admitted".into());
        }
        if active.phase != Phase::Running
            || active.source.is_none()
            || (active.source == Some(capture_protocol::Source::Camera) && !active.camera_ready)
        {
            return Err("configuration requires a ready, active capture source".into());
        }
        if (sensor_changed || reopen) && recording_locked(&active) {
            return Err("trial-sensitive camera controls are locked during recording".into());
        }
        let previous_error = active.configuration_error.take();
        active.pending_configuration_request = Some(request);
        active.pending_camera_reopen = reopen;
        active.configuration_state = Some(state);
        if let Err(error) = sender.try_send(Control::Configuration(bytes, request.0, request.1)) {
            active.pending_configuration_request = None;
            active.pending_camera_reopen = false;
            active.configuration_state = Some(current.clone());
            active.configuration_error = previous_error;
            return Err(match error {
                mpsc::TrySendError::Full(_) => "camera configuration queue is full".into(),
                mpsc::TrySendError::Disconnected(_) => "capture control is disconnected".into(),
            });
        }
        if reopen
            && let Some(cancellation) = active
                .hot_pixel
                .cancel(HotPixelBaselineCancellationReason::CameraReopen)
        {
            let _ = issue_hot_pixel_stop(&sender, cancellation.generation);
        }
        if let Some(record) = calibration_record {
            active.hot_pixel_calibration.begin_application(record);
        } else if reopen {
            active.hot_pixel_calibration.camera_reopen_submitted();
        } else {
            active
                .hot_pixel_calibration
                .invalidate(HotPixelCalibrationInvalidationReason::ConfigurationApplySubmitted);
        }
        drop(active);
        self.notifications.notify();
        self.signal_worker(WakeReason::Control);
        Ok(request.1)
    }

    pub fn start_hot_pixel_baseline(&self) -> Result<u64, String> {
        let sender = self
            .control
            .lock()
            .map_err(|_| "capture control is busy".to_owned())?
            .clone()
            .ok_or_else(|| "capture is not active".to_owned())?;
        let mut active = self
            .inner
            .lock()
            .map_err(|_| "capture state is unavailable".to_owned())?;
        if active.source != Some(capture_protocol::Source::Camera)
            || active.phase != Phase::Running
            || !active.camera_ready
        {
            return Err(
                "hot-pixel baselines require a ready, active camera preview without a replay or synthetic source"
                    .into(),
            );
        }
        if recording_locked(&active) {
            return Err(
                "hot-pixel baselines require recording to be stopped and confirmed idle".into(),
            );
        }
        let mut next = active.hot_pixel.clone();
        let generation = next
            .request_start()
            .map_err(HotPixelBaselineStartError::copy)?;
        let bytes = capture_protocol::encode_hot_pixel_baseline_command(
            UiCommand::StartHotPixelBaseline,
            generation,
        )
        .map_err(|error| format!("could not encode the hot-pixel baseline command: {error}"))?;
        if let Err(error) = sender.try_send(Control::HotPixelBaseline(bytes, generation)) {
            return Err(match error {
                mpsc::TrySendError::Full(_) => "capture control queue is full",
                mpsc::TrySendError::Disconnected(_) => "capture control is disconnected",
            }
            .into());
        }
        active.hot_pixel = next;
        drop(active);
        self.notifications.notify();
        self.signal_worker(WakeReason::Control);
        Ok(generation)
    }

    pub fn stop_hot_pixel_baseline(&self) -> Result<u64, String> {
        let sender = self
            .control
            .lock()
            .map_err(|_| "capture control is busy".to_owned())?
            .clone()
            .ok_or_else(|| "capture is not active".to_owned())?;
        let mut active = self
            .inner
            .lock()
            .map_err(|_| "capture state is unavailable".to_owned())?;
        let mut next = active.hot_pixel.clone();
        let generation = next
            .request_stop()
            .map_err(HotPixelBaselineStopError::copy)?;
        let bytes = capture_protocol::encode_hot_pixel_baseline_command(
            UiCommand::StopHotPixelBaseline,
            generation,
        )
        .map_err(|error| format!("could not encode the hot-pixel baseline command: {error}"))?;
        if let Err(error) = sender.try_send(Control::HotPixelBaseline(bytes, generation)) {
            return Err(match error {
                mpsc::TrySendError::Full(_) => "capture control queue is full",
                mpsc::TrySendError::Disconnected(_) => "capture control is disconnected",
            }
            .into());
        }
        active.hot_pixel = next;
        drop(active);
        self.notifications.notify();
        self.signal_worker(WakeReason::Control);
        Ok(generation)
    }

    pub fn cancel_hot_pixel_baseline(
        &self,
        reason: HotPixelBaselineCancellationReason,
    ) -> Option<u64> {
        let sender = self
            .control
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let mut active = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let cancellation = active.hot_pixel.cancel(reason)?;
        if let Some(sender) = sender {
            let _ = issue_hot_pixel_stop(&sender, cancellation.generation);
        }
        drop(active);
        self.notifications.notify();
        self.signal_worker(WakeReason::Control);
        Some(cancellation.generation)
    }

    pub fn calibrated_recording(&self) -> CalibratedRecordingState {
        self.calibrated_recording
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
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
            let mut calibrated = self
                .calibrated_recording
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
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
        if self
            .calibrated_recording_advancing
            .swap(true, Ordering::AcqRel)
        {
            return CalibratedRecordingAdvance::Waiting;
        }
        let _guard = CalibratedAdvanceGuard(&self.calibrated_recording_advancing);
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
                        let _ = self.stop_hot_pixel_baseline();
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
                                state.submit_mask_apply((session_generation, request_id), mask)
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
                let Some(mask) = state.mask().cloned() else {
                    let failure = CalibratedRecordingFailure {
                        stage: CalibratedRecordingFailureStage::Reopen,
                        reason: CalibratedRecordingFailureReason::CalibrationRecordMissing,
                        detail: "the admitted mask disappeared before the reopen".into(),
                    };
                    self.fail_calibrated_recording(failure.clone());
                    return CalibratedRecordingAdvance::Failed(failure);
                };
                let session_generation = plan.session_generation;
                match self.submit_camera_reopen_state_with_id(*configuration) {
                    Ok(request_id) => {
                        if self
                            .update_calibrated_recording(|state| {
                                state.submit_reopen((session_generation, request_id), mask)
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
                let Some(mask) = state.mask().cloned() else {
                    let failure = CalibratedRecordingFailure {
                        stage: CalibratedRecordingFailureStage::Verification,
                        reason: CalibratedRecordingFailureReason::CalibrationRecordMissing,
                        detail: "the admitted mask disappeared before verification".into(),
                    };
                    self.fail_calibrated_recording(failure.clone());
                    return CalibratedRecordingAdvance::Failed(failure);
                };
                match self.start_hot_pixel_baseline() {
                    Ok(generation) => {
                        let transition = self.update_calibrated_recording(|state| {
                            state.begin_verification(generation, Instant::now(), mask)
                        });
                        if transition.is_err() {
                            let _ = self.stop_hot_pixel_baseline();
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
                let Some(mask) = state.mask().cloned() else {
                    let failure = CalibratedRecordingFailure {
                        stage: CalibratedRecordingFailureStage::RecordingStart,
                        reason: CalibratedRecordingFailureReason::CalibrationNotCurrent,
                        detail: "the admitted mask disappeared after verification".into(),
                    };
                    self.fail_calibrated_recording(failure.clone());
                    return CalibratedRecordingAdvance::Failed(failure);
                };
                let transition =
                    self.update_calibrated_recording(|state| state.complete_verification(mask));
                if transition.is_err() {
                    return CalibratedRecordingAdvance::Waiting;
                }
                CalibratedRecordingAdvance::Completed
            }
            CalibratedRecordingDecision::StartRecording => {
                let Some(mask) = state.mask().cloned() else {
                    let failure = CalibratedRecordingFailure {
                        stage: CalibratedRecordingFailureStage::RecordingStart,
                        reason: CalibratedRecordingFailureReason::CalibrationNotCurrent,
                        detail: "the admitted mask disappeared before recording".into(),
                    };
                    self.fail_calibrated_recording(failure.clone());
                    return CalibratedRecordingAdvance::Failed(failure);
                };
                let destination = plan.destination.clone();
                let accumulation_ms = plan.accumulation_ms;
                let transition = self
                    .update_calibrated_recording(|state| state.begin_recording_start(mask.clone()));
                if transition.is_err() {
                    return CalibratedRecordingAdvance::Waiting;
                }
                match self.start_recording_with_expected_context(
                    destination,
                    accumulation_ms,
                    Some(&plan.recording_context),
                ) {
                    Ok(()) => {
                        let transition = self.update_calibrated_recording(|state| {
                            state.complete_recording_start(mask)
                        });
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
            let mut state = self
                .calibrated_recording
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let stage = CalibratedRecordingFailureStage::from_stage(state.stage())?;
            let generation = state
                .baseline_generation()
                .or_else(|| state.verification_generation());
            let cancellation = CalibratedRecordingCancellation { stage, reason };
            state.cancel(cancellation.clone()).ok()?;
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
            let mut state = self
                .calibrated_recording
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            update(&mut state)
        };
        self.notifications.notify();
        result
    }

    fn fail_calibrated_recording(&self, failure: CalibratedRecordingFailure) {
        let generation = {
            let mut state = self
                .calibrated_recording
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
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

    pub fn stop(&self) {
        self.cancel_calibrated_recording(CalibratedRecordingCancellationReason::SourceNotReady);
        self.cancel_hot_pixel_baseline(HotPixelBaselineCancellationReason::SourceNotReady);
        let mut shutdown = true;
        if let Some(tx) = self
            .control
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            match tx.try_send(Control::Stop) {
                Ok(()) => {
                    shutdown = false;
                    self.signal_worker(WakeReason::Control);
                }
                Err(mpsc::TrySendError::Full(_)) => {}
                Err(mpsc::TrySendError::Disconnected(_)) => {}
            }
        }
        if shutdown {
            self.signal_worker(WakeReason::Shutdown);
        }
    }

    pub fn command(
        &self,
        kind: UiCommand,
        path: String,
        accumulation_ms: u32,
    ) -> Result<(), String> {
        if kind == UiCommand::StartRecording {
            return self.start_recording(path, accumulation_ms);
        }
        if path.len() > 4096 {
            return Err("capture command path exceeds 4096 bytes".into());
        }
        let guard = self
            .control
            .lock()
            .map_err(|_| "capture control is busy".to_owned())?;
        let sender = guard
            .as_ref()
            .ok_or_else(|| "capture is not active".to_owned())?;
        sender
            .try_send(Control::Command(kind, path, accumulation_ms))
            .map_err(|_| "capture command queue is full".to_owned())?;
        self.signal_worker(WakeReason::Control);
        Ok(())
    }

    pub fn update_recording_context(&self, context: RecordingContext) -> Result<(), String> {
        context.validate()?;
        let mut snapshot = self.inner.lock().map_err(|_| "snapshot mutex poisoned")?;
        if snapshot.recording_context_locked
            || (matches!(snapshot.phase, Phase::Running | Phase::Stopping)
                && recording_locked(&snapshot))
        {
            return Err(
                "Recording context is frozen until recording finishes or the source stops.".into(),
            );
        }
        snapshot.recording_context = context;
        drop(snapshot);
        self.notifications.notify();
        Ok(())
    }

    pub fn start_recording(&self, path: String, accumulation_ms: u32) -> Result<(), String> {
        let calibrated_recording = self
            .calibrated_recording
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if calibrated_recording.is_active() {
            return Err(
                "Calibrate and Record is active. Let it start the recording or cancel it first."
                    .into(),
            );
        }
        self.start_recording_with_expected_context(path, accumulation_ms, None)
    }

    fn start_recording_with_expected_context(
        &self,
        path: String,
        accumulation_ms: u32,
        expected_context: Option<&RecordingContext>,
    ) -> Result<(), String> {
        let mut snapshot = self.inner.lock().map_err(|_| "snapshot mutex poisoned")?;
        if snapshot.phase != Phase::Running
            || !matches!(
                snapshot.source,
                Some(capture_protocol::Source::Camera | capture_protocol::Source::Synthetic)
            )
            || (snapshot.source == Some(capture_protocol::Source::Camera) && !snapshot.camera_ready)
        {
            return Err("Recording requires an active camera or synthetic source.".into());
        }
        if recording_locked(&snapshot) {
            return Err("Recording state is unavailable or already active.".into());
        }
        if snapshot.pending_configuration_request.is_some() || snapshot.pending_camera_reopen {
            return Err("Wait for the camera settings request before starting a recording.".into());
        }
        if self.bench_displays_required() {
            let bench = self.bench_state();
            if native_instruments::recording_display_gate(true, &bench).is_err() {
                self.ensure_bench_instruments_started();
                let refreshed = self.bench_state();
                native_instruments::recording_display_gate(true, &refreshed)?;
            }
        }
        if expected_context.is_some_and(|context| snapshot.recording_context != *context) {
            return Err(
                "The recording context changed after the calibration admitted the recording; no recording was started."
                    .into(),
            );
        }
        let recorded_path = snapshot
            .diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.recording.path.as_deref());
        if recording_destination_matches(recorded_path, Some(path.as_str())) {
            return Err("Choose a new recording destination; this path was already used.".into());
        }
        let bytes = recording_context::encode_start_recording(
            &path,
            accumulation_ms,
            &snapshot.recording_context,
        )?;
        let sender = self
            .control
            .lock()
            .map_err(|_| "capture control is busy")?
            .clone()
            .ok_or("capture is not active")?;
        sender
            .try_send(Control::StartRecording(bytes))
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => "capture command queue is full",
                mpsc::TrySendError::Disconnected(_) => "capture control is disconnected",
            })?;
        snapshot.recorded_context = Some(snapshot.recording_context.clone());
        snapshot.recorded_context_path = Some(path);
        snapshot.recording_context_locked = true;
        drop(snapshot);
        if self.bench_displays_required() {
            self.bench_record_event(BenchEvent::RecordingStarted);
        }
        self.notifications.notify();
        self.signal_worker(WakeReason::Control);
        Ok(())
    }

    pub fn submit_replay_analysis_request(
        &self,
        request: ReplayAnalysisRequest,
    ) -> Result<(), String> {
        let snapshot = self.snapshot();
        if snapshot.source != Some(capture_protocol::Source::Replay)
            || snapshot.phase != Phase::Running
        {
            return Err("replay analysis requires an active replay source".into());
        }
        let ready = snapshot
            .replay_analysis_ready
            .as_ref()
            .ok_or_else(|| "replay analysis has no validated backend snapshot".to_owned())?;
        let is_relocation = matches!(&request.operation, ReplayOperation::RelocateSource { .. });
        if ready.generation != request.generation
            || (!is_relocation && ready.snapshot.timeline.source_path != request.input_path)
        {
            return Err("replay analysis request source or generation is stale".into());
        }
        let is_export = matches!(&request.operation, ReplayOperation::ExportClip { .. });
        let bytes = crate::replay_analysis_wire::encode_request(&request)?;
        let mut request_state = self
            .replay_request_state
            .lock()
            .map_err(|_| "replay request state is busy".to_owned())?;
        if request_state.generation != request.generation.0 {
            *request_state = ReplayRequestState {
                generation: request.generation.0,
                ..ReplayRequestState::default()
            };
        }
        if request_state.pending.is_some() {
            return Err("a replay-analysis request is already awaiting acknowledgement".into());
        }
        if request.request_id.0 == 0 || request.request_id.0 <= request_state.last_request_id {
            return Err("replay-analysis request ID is stale or non-monotonic".into());
        }
        let sender = self
            .control
            .lock()
            .map_err(|_| "capture control is busy".to_owned())?
            .clone()
            .ok_or_else(|| "capture is not active".to_owned())?;
        sender
            .try_send(Control::ReplayAnalysis(
                bytes,
                request.generation.0,
                request.request_id.0,
            ))
            .map_err(|_| "replay-analysis control queue is full".to_owned())?;
        request_state.last_request_id = request.request_id.0;
        request_state.pending = Some((request.generation.0, request.request_id.0, is_export));
        self.signal_worker(WakeReason::Control);
        Ok(())
    }

    pub fn cancel_replay_export(&self, request: ReplayExportCancelRequest) -> Result<(), String> {
        let snapshot = self.snapshot();
        if snapshot.source != Some(capture_protocol::Source::Replay)
            || snapshot.phase != Phase::Running
        {
            return Err("clip export cancellation requires an active replay source".into());
        }
        let request_state = self
            .replay_request_state
            .lock()
            .map_err(|_| "replay request state is busy".to_owned())?;
        if request_state.pending != Some((request.generation.0, request.export_request_id.0, true))
        {
            return Err("clip export cancellation request is stale".into());
        }
        let bytes = crate::replay_analysis_wire::encode_cancel(&request)?;
        let sender = self
            .control
            .lock()
            .map_err(|_| "capture control is busy".to_owned())?
            .clone()
            .ok_or_else(|| "capture is not active".to_owned())?;
        sender
            .try_send(Control::ReplayExportCancel(
                bytes,
                request.generation.0,
                request.export_request_id.0,
            ))
            .map_err(|_| "replay export cancellation queue is full".to_owned())?;
        self.signal_worker(WakeReason::Control);
        Ok(())
    }

    pub fn take_replay_analysis_events(&self) -> Vec<ReplayAnalysisEvent> {
        let events = {
            let mut queue = self
                .replay_analysis_events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            queue.drain(..).collect::<Vec<_>>()
        };
        {
            let mut state = self
                .replay_request_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for event in &events {
                if let ReplayAnalysisEvent::Result(result) = event
                    && state.pending.is_some_and(|pending| {
                        pending.0 == result.generation.0 && pending.1 == result.request_id.0
                    })
                {
                    state.pending = None;
                }
            }
        }
        events
    }

    fn signal_worker(&self, reason: WakeReason) {
        if let Some(latch) = self
            .event_latch
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            latch.signal(reason);
        }
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        let send_result = {
            let lifecycle = self
                .bench_lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match &*lifecycle {
                BenchLifecycle::Active { handle, .. } => handle.set_displays_on(),
                _ => Ok(()),
            }
        };
        match send_result {
            Ok(()) => {}
            Err(error) => {
                self.bench_shared().record_bench_event(
                    BenchEvent::CommandFailed(error.to_string()),
                    &self.notifications,
                );
            }
        }
        let active = matches!(
            self.inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .phase,
            Phase::Starting | Phase::Running | Phase::Stopping
        );
        if Arc::strong_count(&self.control) != 1 || !active {
            return;
        }
        self.signal_worker(WakeReason::Shutdown);
        if let Some(sender) = self
            .control
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            let _ = sender.try_send(Control::Stop);
        }
    }
}

fn fail_hot_pixel_request(snapshot: &mut Snapshot, generation: u64, message: &str) {
    snapshot.hot_pixel.fail(generation, message);
}

fn encode_hot_pixel_stop(generation: u64) -> Result<Vec<u8>, String> {
    capture_protocol::encode_hot_pixel_baseline_command(UiCommand::StopHotPixelBaseline, generation)
        .map_err(|error| format!("could not encode the hot-pixel baseline command: {error}"))
}

fn issue_hot_pixel_stop(sender: &SyncSender<Control>, generation: u64) -> Result<(), String> {
    let bytes = encode_hot_pixel_stop(generation)?;
    sender
        .try_send(Control::HotPixelBaseline(bytes, generation))
        .map_err(|error| match error {
            mpsc::TrySendError::Full(_) => "capture control queue is full".to_owned(),
            mpsc::TrySendError::Disconnected(_) => "capture control is disconnected".to_owned(),
        })
        .map(|_| ())
}

fn source_ready_for_hot_pixel(snapshot: &Snapshot) -> bool {
    snapshot.source == Some(capture_protocol::Source::Camera)
        && snapshot.phase == Phase::Running
        && snapshot.camera_ready
}

fn reconcile_hot_pixel_baseline_readiness(snapshot: &mut Snapshot) -> Option<u64> {
    if source_ready_for_hot_pixel(snapshot) {
        return None;
    }
    snapshot
        .hot_pixel
        .cancel(HotPixelBaselineCancellationReason::SourceNotReady)
        .map(|cancellation| cancellation.generation)
}

fn accept_hot_pixel_baseline_report(
    snapshot: &mut Snapshot,
    report: HotPixelBaselineReport,
) -> bool {
    let disposition = snapshot.hot_pixel.accept_report(&report);
    if disposition.is_accepted() {
        attach_hot_pixel_calibration_verification(snapshot, &report);
    }
    disposition.is_accepted()
}

fn raw_evidence_path(recording_path: &str) -> String {
    std::path::Path::new(recording_path)
        .with_extension("evt3")
        .to_string_lossy()
        .into_owned()
}

fn recording_destination_matches(recorded: Option<&str>, requested: Option<&str>) -> bool {
    let (Some(recorded), Some(requested)) = (recorded, requested) else {
        return false;
    };
    recorded == requested || recorded == raw_evidence_path(requested)
}

fn recording_locked(snapshot: &Snapshot) -> bool {
    if snapshot.recording_context_locked {
        return true;
    }
    let Some(recording) = snapshot
        .diagnostics
        .as_ref()
        .map(|diagnostics| &diagnostics.recording)
    else {
        return true;
    };
    let Some(phase) = recording.phase else {
        return true;
    };
    matches!(
        phase,
        capture_protocol::wire::RecordingPhase::Starting
            | capture_protocol::wire::RecordingPhase::Recording
            | capture_protocol::wire::RecordingPhase::Flushing
    ) || (phase == capture_protocol::wire::RecordingPhase::Failed && !recording.retry_allowed())
}

fn reconcile_recording_context(
    snapshot: &mut Snapshot,
    recording: &capture_protocol::RecordingDiagnostics,
) {
    if !recording_destination_matches(
        recording.path.as_deref(),
        snapshot.recorded_context_path.as_deref(),
    ) {
        return;
    }
    if (recording.phase == Some(capture_protocol::wire::RecordingPhase::Completed)
        && recording.finalized)
        || (recording.phase == Some(capture_protocol::wire::RecordingPhase::Failed)
            && recording.retry_allowed())
    {
        snapshot.recording_context_locked = false;
    } else if matches!(
        recording.phase,
        Some(
            capture_protocol::wire::RecordingPhase::Starting
                | capture_protocol::wire::RecordingPhase::Recording
                | capture_protocol::wire::RecordingPhase::Flushing
                | capture_protocol::wire::RecordingPhase::Failed
        )
    ) {
        snapshot.recording_context_locked = true;
    }
}

fn validate_live_sensor_changes(
    before: &configuration::DeviceSensorConfiguration,
    after: &configuration::DeviceSensorConfiguration,
    capabilities: Option<&Evk4DeviceCapabilities>,
) -> Result<(), String> {
    use capture_protocol::wire::{AttributeId as Id, ChangeMode, ConstraintKnowledge};

    let changes = [
        (Id::BiasPr, before.biases.pr != after.biases.pr),
        (Id::BiasFo, before.biases.fo != after.biases.fo),
        (Id::BiasHpf, before.biases.hpf != after.biases.hpf),
        (
            Id::BiasDiffOn,
            before.biases.diff_on != after.biases.diff_on,
        ),
        (Id::BiasDiff, before.biases.diff != after.biases.diff),
        (
            Id::BiasDiffOff,
            before.biases.diff_off != after.biases.diff_off,
        ),
        (Id::BiasInv, before.biases.inv != after.biases.inv),
        (Id::BiasRefr, before.biases.refr != after.biases.refr),
        (Id::BiasReqpuy, before.biases.reqpuy != after.biases.reqpuy),
        (Id::BiasReqpux, before.biases.reqpux != after.biases.reqpux),
        (
            Id::BiasSendreqpdy,
            before.biases.sendreqpdy != after.biases.sendreqpdy,
        ),
        (
            Id::BiasUnknown1,
            before.biases.unknown_1 != after.biases.unknown_1,
        ),
        (
            Id::BiasUnknown2,
            before.biases.unknown_2 != after.biases.unknown_2,
        ),
        (Id::XMask, before.x_mask != after.x_mask),
        (Id::YMask, before.y_mask != after.y_mask),
        (Id::PixelMask, before.pixel_mask != after.pixel_mask),
        (
            Id::MaskIntersectionOnly,
            before.mask_intersection_only != after.mask_intersection_only,
        ),
        (
            Id::EnableExternalTrigger,
            before.enable_external_trigger != after.enable_external_trigger,
        ),
        (
            Id::EnableOutput,
            before.enable_output != after.enable_output,
        ),
        (Id::Clock, before.clock != after.clock),
        (Id::RateLimiter, before.rate_limiter != after.rate_limiter),
    ];
    let capabilities =
        capabilities.ok_or_else(|| "camera capabilities are not available".to_owned())?;
    for (id, changed) in changes {
        if !changed {
            continue;
        }
        let descriptor = capabilities
            .attributes
            .iter()
            .find(|item| item.id == id)
            .ok_or_else(|| format!("camera does not describe writable attribute {id:?}"))?;
        if !descriptor.writable || descriptor.change_mode != ChangeMode::LiveUpdate {
            return Err(format!(
                "camera attribute {id:?} is not writable as a live update"
            ));
        }
        let is_bias = matches!(
            id,
            Id::BiasPr
                | Id::BiasFo
                | Id::BiasHpf
                | Id::BiasDiffOn
                | Id::BiasDiff
                | Id::BiasDiffOff
                | Id::BiasInv
                | Id::BiasRefr
                | Id::BiasReqpuy
                | Id::BiasReqpux
                | Id::BiasSendreqpdy
                | Id::BiasUnknown1
                | Id::BiasUnknown2
        );
        if is_bias {
            let bounds = &descriptor.bounds;
            let native_threshold_representation = capabilities.model
                == capture_protocol::wire::DeviceModel::PropheseeEvk4
                && capabilities.driver_name == "neuromorphic_drivers"
                && capabilities.driver_version == "0.17.0"
                && matches!(id, Id::BiasDiffOn | Id::BiasDiffOff);
            if native_threshold_representation {
                if bounds.knowledge != ConstraintKnowledge::Known
                    || bounds.provenance != capture_protocol::wire::ConstraintProvenance::WireType
                    || bounds.minimum != Some(configuration::CapabilityValue::Int16(0))
                    || bounds.maximum
                        != Some(configuration::CapabilityValue::Int16(i16::from(u8::MAX)))
                    || bounds.tuple_length != 0
                    || bounds.minimum_provenance
                        != capture_protocol::wire::ConstraintProvenance::WireType
                    || bounds.maximum_provenance
                        != capture_protocol::wire::ConstraintProvenance::WireType
                {
                    return Err(format!(
                        "native threshold representation bounds are invalid for {id:?}"
                    ));
                }
            } else if bounds.knowledge != ConstraintKnowledge::Known
                || bounds.provenance != capture_protocol::wire::ConstraintProvenance::DeviceReadback
                || bounds.minimum_provenance
                    != capture_protocol::wire::ConstraintProvenance::DeviceReadback
                || bounds.maximum_provenance
                    != capture_protocol::wire::ConstraintProvenance::DeviceReadback
            {
                return Err(format!(
                    "device-reported safe bounds are unavailable for {id:?}"
                ));
            }
        }
    }
    let mut bias_bounds = std::collections::BTreeMap::new();
    for (name, id) in [
        ("pr", Id::BiasPr),
        ("fo", Id::BiasFo),
        ("hpf", Id::BiasHpf),
        ("diff_on", Id::BiasDiffOn),
        ("diff", Id::BiasDiff),
        ("diff_off", Id::BiasDiffOff),
        ("inv", Id::BiasInv),
        ("refr", Id::BiasRefr),
        ("reqpuy", Id::BiasReqpuy),
        ("reqpux", Id::BiasReqpux),
        ("sendreqpdy", Id::BiasSendreqpdy),
        ("unknown_1", Id::BiasUnknown1),
        ("unknown_2", Id::BiasUnknown2),
    ] {
        if let Some(descriptor) = capabilities.attributes.iter().find(|item| item.id == id)
            && let (
                Some(configuration::CapabilityValue::Int16(minimum)),
                Some(configuration::CapabilityValue::Int16(maximum)),
            ) = (&descriptor.bounds.minimum, &descriptor.bounds.maximum)
        {
            bias_bounds.insert(name, (*minimum, *maximum));
        }
    }
    configuration::validate_sensor_configuration(after, Some(&bias_bounds))
        .map_err(|error| format!("camera configuration validation failed: {error:?}"))
}

fn accept_configuration_state(
    snapshot: &mut Snapshot,
    state: ConfigurationState,
) -> Result<(), String> {
    let pending = snapshot.pending_configuration_request;
    let previous = snapshot.configuration_state.as_ref();
    let reopen_generation = snapshot.pending_camera_reopen
        && pending.is_some_and(|(generation, request_id)| {
            previous.is_some_and(|old| {
                old.session_generation == generation && old.request_id == request_id
            }) && state.session_generation > generation
                && state.request_id == 1
                && state.acknowledged_request_id == 1
                && state.apply_status == capture_protocol::wire::ApplyStatus::AppliedUnverified
                && state.current.as_ref() == Some(&state.requested)
                && state.applied.as_ref() == Some(&state.requested)
                && state.recording.phase == capture_protocol::wire::RecordingPhase::Idle
                && previous.is_some_and(|old| old.requested == state.requested)
        });
    if snapshot.configuration_state.as_ref().is_some_and(|old| {
        (old.session_generation != state.session_generation && !reopen_generation)
            || (state.request_id < old.request_id && !reopen_generation)
            || (state.session_generation == old.session_generation
                && state.acknowledged_request_id < old.acknowledged_request_id)
    }) {
        if snapshot.configuration_state.as_ref().is_some_and(|old| {
            old.session_generation < state.session_generation && !reopen_generation
        }) {
            snapshot.hot_pixel_calibration.session_generation_changed();
            snapshot
                .hot_pixel
                .cancel(HotPixelBaselineCancellationReason::SessionGenerationChanged);
        }
        return Err("stale configuration state ignored".into());
    }
    let generation_changed =
        previous.is_some_and(|old| old.session_generation != state.session_generation);
    let matching_pending =
        pending == Some((state.session_generation, state.request_id)) || reopen_generation;
    if let Some((generation, request_id)) = pending {
        if (generation != state.session_generation || request_id != state.request_id)
            && !reopen_generation
        {
            return Err("stale configuration acknowledgement ignored".into());
        }
        let previous_acknowledgement = previous
            .filter(|old| old.session_generation == state.session_generation)
            .map_or(0, |old| old.acknowledged_request_id);
        let matching_request_id = if reopen_generation {
            state.request_id
        } else {
            request_id
        };
        match state.apply_status {
            capture_protocol::wire::ApplyStatus::DriverCallReturned => {
                if state.acknowledged_request_id != previous_acknowledgement
                    || previous.is_some_and(|old| {
                        state.current != old.current
                            || state.current_origin != old.current_origin
                            || state.applied != old.applied
                            || state.applied_origin != old.applied_origin
                    })
                {
                    return Err("DriverCallReturned changed an acknowledged camera shadow".into());
                }
            }
            capture_protocol::wire::ApplyStatus::Rejected
            | capture_protocol::wire::ApplyStatus::Failed => {
                if state.acknowledged_request_id != previous_acknowledgement {
                    return Err("failed configuration changed the acknowledged request ID".into());
                }
                if previous.is_some_and(|old| {
                    state.current != old.current
                        || state.current_origin != old.current_origin
                        || state.applied != old.applied
                        || state.applied_origin != old.applied_origin
                }) {
                    return Err("failed configuration changed an acknowledged camera shadow".into());
                }
            }
            _ => {
                if state.acknowledged_request_id != 0
                    && state.acknowledged_request_id != matching_request_id
                    && state.acknowledged_request_id != previous_acknowledgement
                {
                    return Err("configuration acknowledgement request ID is stale".into());
                }
            }
        }
    }
    let applied_acknowledgement = state.request_id == state.acknowledged_request_id
        && matches!(
            state.apply_status,
            capture_protocol::wire::ApplyStatus::AppliedUnverified
                | capture_protocol::wire::ApplyStatus::VerifiedReadback
        );
    if applied_acknowledgement {
        snapshot.acknowledged_configuration = state.applied.clone();
    }
    let calibration_session_generation = state.session_generation;
    let calibration_request_id = state.request_id;
    let calibration_apply_status = state.apply_status;
    let calibration_mask = state
        .applied
        .as_ref()
        .unwrap_or(&state.requested)
        .pixel_mask
        .clone();
    let calibration_baseline_generation = snapshot.hot_pixel.requested_generation();
    if generation_changed {
        if reopen_generation {
            snapshot.hot_pixel_calibration.camera_reopened(
                calibration_session_generation,
                calibration_baseline_generation,
            );
            snapshot
                .hot_pixel
                .cancel(HotPixelBaselineCancellationReason::CameraReopen);
        } else {
            snapshot.hot_pixel_calibration.session_generation_changed();
            snapshot
                .hot_pixel
                .cancel(HotPixelBaselineCancellationReason::SessionGenerationChanged);
        }
    }
    if matches!(
        calibration_apply_status,
        capture_protocol::wire::ApplyStatus::Rejected | capture_protocol::wire::ApplyStatus::Failed
    ) {
        snapshot
            .hot_pixel_calibration
            .configuration_rejected(calibration_session_generation, calibration_request_id);
    }
    if applied_acknowledgement {
        snapshot
            .hot_pixel_calibration
            .observe_applied_mask(&calibration_mask);
    }
    let terminal_request = matching_pending
        && matches!(
            state.apply_status,
            capture_protocol::wire::ApplyStatus::DriverCallReturned
                | capture_protocol::wire::ApplyStatus::Rejected
                | capture_protocol::wire::ApplyStatus::Failed
        )
        || matching_pending && applied_acknowledgement;
    if terminal_request {
        snapshot.pending_configuration_request = None;
        snapshot.pending_camera_reopen = false;
    }
    if generation_changed {
        snapshot.session_errors.clear();
        snapshot.stderr.clear();
    }
    snapshot.configuration_error = state.error.clone();
    snapshot.configuration_state = Some(state);
    Ok(())
}

fn fail_pending_configuration(snapshot: &mut Snapshot, request: (u64, u64), error: &str) -> bool {
    if snapshot.pending_configuration_request != Some(request) {
        return false;
    }
    snapshot
        .hot_pixel_calibration
        .configuration_rejected(request.0, request.1);
    if let Some(state) = snapshot.configuration_state.as_mut()
        && (state.session_generation, state.request_id) == request
    {
        state.apply_status = capture_protocol::wire::ApplyStatus::Failed;
        state.error = Some(error.to_owned());
    }
    snapshot.pending_configuration_request = None;
    snapshot.pending_camera_reopen = false;
    snapshot.configuration_error = Some(error.to_owned());
    true
}

fn set(
    inner: &Arc<Mutex<Snapshot>>,
    notifications: &Arc<NotificationRegistry>,
    f: impl FnOnce(&mut Snapshot),
) {
    {
        let mut s = inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        f(&mut s);
        reconcile_hot_pixel_baseline_readiness(&mut s);
        drop(s);
        notifications.notify();
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MessageReceived {
    #[default]
    Pending,
    Received,
}

impl MessageReceived {
    fn from_received(received: bool) -> Self {
        if received {
            Self::Received
        } else {
            Self::Pending
        }
    }

    fn is_received(self) -> bool {
        matches!(self, Self::Received)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PipeState {
    #[default]
    Open,
    Closed,
}

impl PipeState {
    fn is_closed(self) -> bool {
        matches!(self, Self::Closed)
    }
}

#[derive(Default)]
struct ReaderState {
    finished: MessageReceived,
    frame: Option<PreviewFrame>,
    total_events: u64,
    session_errors: VecDeque<SessionDiagnostic>,
    error: Option<String>,
    diagnostics: Option<Diagnostics>,
    diagnostics_tag: Option<(u64, u64)>,
    device_capabilities: Option<Evk4DeviceCapabilities>,
    configuration_state: Option<ConfigurationState>,
    replay_analysis_ready: Option<ReplayAnalysisReady>,
    hot_pixel_reports: VecDeque<capture_protocol::HotPixelBaselineReport>,
    piezo_builder: crate::piezo_graph::PiezoSignalBuilder,
    piezo_dirty: bool,
    camera: MessageReceived,
    stdout: PipeState,
    stderr: String,
    stderr_pipe: PipeState,
}

impl ReaderState {
    fn push_session_error(&mut self, category: &str, message: &str) {
        let diagnostic = SessionDiagnostic::from_worker(category, message);
        if self.session_errors.iter().any(|existing| {
            existing.category == diagnostic.category && existing.detail == diagnostic.detail
        }) {
            return;
        }
        if self.session_errors.len() == MAX_SESSION_DIAGNOSTICS {
            self.session_errors.pop_front();
        }
        self.session_errors.push_back(diagnostic);
    }

    fn push_stderr(&mut self, message: &str) {
        for character in message.chars().chain(std::iter::once('\n')) {
            if self.stderr.len() + character.len_utf8() > STDERR_LIMIT {
                break;
            }
            self.stderr.push(character);
        }
    }
}

fn accept_worker_diagnostics(state: &mut ReaderState, diagnostics: Diagnostics) -> bool {
    let generation = diagnostics.session_generation;
    let sequence = diagnostics.diagnostic_sequence;
    if generation == 0 || sequence == 0 {
        if state.diagnostics_tag.is_some() {
            return false;
        }
    } else {
        if let Some((accepted_generation, accepted_sequence)) = state.diagnostics_tag
            && (generation < accepted_generation
                || (generation == accepted_generation && sequence <= accepted_sequence))
        {
            return false;
        }
        state.diagnostics_tag = Some((generation, sequence));
    }
    let prior = state.diagnostics.as_ref().map(|value| &value.recording);
    let prior_terminal_failure = prior.is_some_and(|recording| {
        recording.phase == Some(capture_protocol::wire::RecordingPhase::Failed)
            && !recording.retry_allowed()
    });
    let reports_failure =
        diagnostics.recording.phase == Some(capture_protocol::wire::RecordingPhase::Failed);
    if !prior_terminal_failure || reports_failure {
        state.diagnostics = Some(diagnostics);
        true
    } else {
        false
    }
}

fn queue_replay_analysis_event(
    queue: &Arc<Mutex<VecDeque<ReplayAnalysisEvent>>>,
    event: ReplayAnalysisEvent,
) {
    let mut queue = queue
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match &event {
        ReplayAnalysisEvent::Progress(progress) => {
            if let Some(index) = queue.iter().position(|existing| {
                matches!(existing, ReplayAnalysisEvent::Progress(previous)
                    if previous.generation == progress.generation
                        && previous.request_id == progress.request_id)
            }) {
                queue.remove(index);
            }
        }
        ReplayAnalysisEvent::Result(result) => {
            if let Some(index) = queue.iter().position(|existing| {
                matches!(existing, ReplayAnalysisEvent::Result(previous)
                    if previous.generation == result.generation
                        && previous.request_id == result.request_id)
            }) {
                queue.remove(index);
            }
        }
    }
    if queue.len() >= 64 {
        if let Some(index) = queue
            .iter()
            .position(|existing| matches!(existing, ReplayAnalysisEvent::Progress(_)))
        {
            queue.remove(index);
        } else {
            queue.pop_front();
        }
    }
    queue.push_back(event);
}

fn append_limited(target: &mut String, value: &str) {
    for character in value.chars() {
        if target.len() + character.len_utf8() > STDERR_LIMIT {
            break;
        }
        target.push(character);
    }
}

fn send_shutdown_command(
    child_stdin: &mut ControlPipe<std::process::ChildStdin>,
    stderr_text: &mut String,
) -> bool {
    let bytes = capture_protocol::encode_command(UiCommand::Shutdown, "", 0);
    if let Err(error) = child_stdin.send(&bytes) {
        append_limited(
            stderr_text,
            &format!("graceful shutdown command delivery failed: {error}\\n"),
        );
        return false;
    }
    true
}

struct StopRequest<'a> {
    child_pid: &'a str,
    shutdown_input: Option<&'a mut ControlPipe<std::process::ChildStdin>>,
    inner: &'a Arc<Mutex<Snapshot>>,
    notifications: &'a Arc<NotificationRegistry>,
    latch: &'a Arc<EventLatch>,
    watchdog_cancel: &'a mut Option<mpsc::Receiver<()>>,
    stop_watchdog: &'a mut Option<thread::JoinHandle<()>>,
    stopping: &'a mut bool,
    stderr_text: &'a mut String,
    message: &'a str,
}

fn request_stop(request: StopRequest<'_>) {
    let StopRequest {
        child_pid,
        shutdown_input,
        inner,
        notifications,
        latch,
        watchdog_cancel,
        stop_watchdog,
        stopping,
        stderr_text,
        message,
    } = request;
    if *stopping {
        return;
    }
    *stopping = true;
    set(inner, notifications, |snapshot| {
        snapshot.phase = Phase::Stopping;
        snapshot.message = message.to_owned();
    });
    if let Some(cancelled) = watchdog_cancel.take() {
        let watchdog_latch = Arc::clone(latch);
        *stop_watchdog = Some(thread::spawn(move || {
            if matches!(
                cancelled.recv_timeout(STOP_TIMEOUT),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                watchdog_latch.signal(WakeReason::StopWatchdog);
            }
        }));
    }
    if !shutdown_input.is_some_and(|input| send_shutdown_command(input, stderr_text)) {
        let process_group = format!("-{child_pid}");
        if let Err(error) = Command::new("/bin/kill")
            .args(["-s", "INT", &process_group])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            stderr_text.push_str(&format!("interrupt signal failed: {error}\n"));
        }
    }
}

fn bench_display_state_path() -> PathBuf {
    if let Some(path) = std::env::var_os("PROPHESEE_BENCH_STATE_PATH") {
        return PathBuf::from(path);
    }
    #[cfg(test)]
    {
        return std::env::temp_dir().join(format!(
            "prophesee-bench-state-test-{}.state",
            std::process::id()
        ));
    }
    #[allow(unreachable_code)]
    {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        home.join("Library/Application Support/Prophesee Capture/bench-displays.state")
    }
}

fn read_bench_captures(path: &std::path::Path) -> native_instruments::CapturedDisplaySettings {
    let Ok(contents) = std::fs::read_to_string(path) else {
        return native_instruments::CapturedDisplaySettings::default();
    };
    let mut captured = native_instruments::CapturedDisplaySettings::default();
    for line in contents.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "wavegen_display_on" => {
                captured.wavegen_display_on = value.parse().ok();
            }
            "scope_waveform_intensity" => {
                captured.scope_waveform_intensity = value.parse().ok();
            }
            "scope_labels_on" => {
                captured.scope_labels_on = value.parse().ok();
            }
            "scope_ch4_display_on" => {
                captured.scope_ch4_display_on = value.parse().ok();
            }
            _ => {}
        }
    }
    captured
}

fn write_bench_captures(
    path: &std::path::Path,
    captured: &native_instruments::CapturedDisplaySettings,
) -> Result<(), std::io::Error> {
    let mut body = String::new();
    if let Some(value) = captured.wavegen_display_on {
        body.push_str(&format!("wavegen_display_on={value}\n"));
    }
    if let Some(value) = captured.scope_waveform_intensity {
        body.push_str(&format!("scope_waveform_intensity={value}\n"));
    }
    if let Some(value) = captured.scope_labels_on {
        body.push_str(&format!("scope_labels_on={value}\n"));
    }
    if let Some(value) = captured.scope_ch4_display_on {
        body.push_str(&format!("scope_ch4_display_on={value}\n"));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        BENCH_CAPTURE_TEMP_SEQUENCE.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::write(&temp, body)?;
    std::fs::rename(&temp, path)
}

static BENCH_CAPTURE_TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

enum BenchHandleCommand {
    SetOff,
    SetOn,
    Seed(native_instruments::CapturedDisplaySettings),
}

#[derive(Clone)]
struct BenchSharedArcs {
    lifecycle: Arc<Mutex<BenchLifecycle>>,
    state_path: PathBuf,
}

impl BenchSharedArcs {
    fn apply(&self, event: BenchEvent) -> Result<BenchTransitionEffects, BenchTransitionError> {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        lifecycle.transition(event)
    }

    fn apply_and_execute(
        &self,
        event: BenchEvent,
        notifications: &Arc<NotificationRegistry>,
    ) -> Result<(), BenchTransitionError> {
        let effects = self.apply(event)?;
        self.execute(effects, notifications);
        Ok(())
    }

    fn record_bench_event(&self, event: BenchEvent, notifications: &Arc<NotificationRegistry>) {
        if let Err(error) = self.apply_and_execute(event, notifications)
            && let Ok(()) = self.apply_and_execute(
                BenchEvent::CommandFailed(format!("bench lifecycle transition failed: {error}")),
                notifications,
            )
        {}
    }

    fn execute(&self, effects: BenchTransitionEffects, notifications: &Arc<NotificationRegistry>) {
        for step in effects.steps {
            self.execute_step(step, notifications);
        }
    }

    fn execute_step(&self, step: BenchEffect, notifications: &Arc<NotificationRegistry>) {
        match step {
            BenchEffect::SpawnStart => self.execute_spawn_start(notifications),
            BenchEffect::SetDisplaysOff => {
                self.execute_handle_command(BenchHandleCommand::SetOff, notifications)
            }
            BenchEffect::SetDisplaysOn => {
                self.execute_handle_command(BenchHandleCommand::SetOn, notifications)
            }
            BenchEffect::SeedCaptures(captured) => {
                self.execute_handle_command(BenchHandleCommand::Seed(captured), notifications)
            }
            BenchEffect::ReconcileDisplaysOff => {
                let needs_off = {
                    let lifecycle = self
                        .lifecycle
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    match &*lifecycle {
                        BenchLifecycle::Active { handle, .. } => {
                            let state = handle.state();
                            Self::display_needs_off(&state.wavegen_display)
                                || Self::display_needs_off(&state.scope_display)
                        }
                        _ => false,
                    }
                };
                if needs_off {
                    self.execute_handle_command(BenchHandleCommand::SetOff, notifications);
                } else {
                    self.record_bench_event(BenchEvent::CommandCompleted, notifications);
                }
            }
            BenchEffect::ReconcileDisplaysOn => {
                let confirmed_darkened = {
                    let lifecycle = self
                        .lifecycle
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    match &*lifecycle {
                        BenchLifecycle::Active { handle, .. } => {
                            let state = handle.state();
                            state.wavegen_display
                                == native_instruments::InstrumentDisplayState::DarkConfirmed
                                || state.scope_display
                                    == native_instruments::InstrumentDisplayState::BlankedConfirmed
                        }
                        _ => false,
                    }
                };
                if confirmed_darkened {
                    self.execute_handle_command(BenchHandleCommand::SetOn, notifications);
                } else {
                    self.record_bench_event(BenchEvent::CommandCompleted, notifications);
                }
            }
            BenchEffect::PersistCaptures(captured) => {
                let result = if captured.any() {
                    write_bench_captures(&self.state_path, &captured)
                } else {
                    match std::fs::remove_file(&self.state_path) {
                        Ok(()) => Ok(()),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                        Err(error) => Err(error),
                    }
                };
                match result {
                    Ok(()) => {
                        self.record_bench_event(
                            BenchEvent::PersistedWriteCompleted(captured),
                            notifications,
                        );
                    }
                    Err(error) => {
                        self.record_bench_event(
                            BenchEvent::PersistWriteFailed(format!(
                                "could not persist bench display captures: {error}"
                            )),
                            notifications,
                        );
                    }
                }
            }
        }
    }

    fn display_needs_off(state: &native_instruments::InstrumentDisplayState) -> bool {
        matches!(
            state,
            native_instruments::InstrumentDisplayState::Unknown
                | native_instruments::InstrumentDisplayState::Failed { .. }
                | native_instruments::InstrumentDisplayState::Unreachable
        )
    }

    fn execute_handle_command(
        &self,
        command: BenchHandleCommand,
        notifications: &Arc<NotificationRegistry>,
    ) {
        let result = {
            let lifecycle = self
                .lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match &*lifecycle {
                BenchLifecycle::Active {
                    handle, recording, ..
                } => match command {
                    BenchHandleCommand::SetOff => handle.set_displays_off(),
                    BenchHandleCommand::SetOn => {
                        if *recording == BenchRecordingPhase::DarkenedForRecording {
                            Ok(())
                        } else {
                            handle.set_displays_on()
                        }
                    }
                    BenchHandleCommand::Seed(captured) => handle.seed_captures(captured),
                },
                _ => Err(native_instruments::InstrumentError::WorkerUnavailable {
                    message: "bench instruments are not active".to_owned(),
                }),
            }
        };
        match result {
            Ok(()) => {
                self.record_bench_event(BenchEvent::CommandCompleted, notifications);
            }
            Err(error) => {
                self.record_bench_event(
                    BenchEvent::CommandFailed(error.to_string()),
                    notifications,
                );
            }
        }
    }

    fn execute_spawn_start(&self, notifications: &Arc<NotificationRegistry>) {
        let shared = self.clone();
        let thread_notifications = Arc::clone(notifications);
        let spawned = thread::Builder::new()
            .name("bench-instruments-start".to_owned())
            .spawn(move || {
                match shared.apply(BenchEvent::StartSpawned) {
                    Ok(_) => {}
                    Err(_) => return,
                }
                let started = std::panic::catch_unwind(native_instruments::BenchInstruments::start);
                match started {
                    Ok((handle, receiver)) => {
                        match shared.apply(BenchEvent::StartInstalled(handle)) {
                            Ok(effects) => {
                                let forwarder_notifications = Arc::clone(&thread_notifications);
                                let forwarder_shared = shared.clone();
                                let forwarded = thread::Builder::new()
                                    .name("bench-instruments-updates".to_owned())
                                    .spawn(move || {
                                        while let Ok(update) = receiver.recv() {
                                            forwarder_shared.record_bench_event(
                                                BenchEvent::CapturesChanged(update.captured),
                                                &forwarder_notifications,
                                            );
                                            forwarder_notifications.notify();
                                        }
                                    });
                                shared.execute(effects, &thread_notifications);
                                if forwarded.is_err() {
                                    shared.record_bench_event(
                                        BenchEvent::CommandFailed(
                                            "bench instruments update forwarder could not be started"
                                                .to_owned(),
                                    ),
                                        &thread_notifications,
                                    );
                                }
                            }
                            Err(error) => {
                                shared.record_bench_event(
                                    BenchEvent::CommandFailed(error.to_string()),
                                    &thread_notifications,
                                );
                            }
                        }
                    }
                    Err(_) => {
                        shared.record_bench_event(
                            BenchEvent::StartFailed(
                                "bench instruments discovery failed".to_owned(),
                            ),
                            &thread_notifications,
                        );
                    }
                }
                thread_notifications.notify();
            });
        if spawned.is_err() {
            self.record_bench_event(
                BenchEvent::StartFailed(
                    "bench instruments start thread could not be started".to_owned(),
                ),
                notifications,
            );
            notifications.notify();
        }
    }
}

fn restore_bench_displays(bench: &BenchSharedArcs, notifications: &Arc<NotificationRegistry>) {
    let finished = bench.apply(BenchEvent::RecordingFinished);
    let effects = match finished {
        Ok(effects) => effects,
        Err(_) => match bench.apply(BenchEvent::RecordingFinishedUndarkened) {
            Ok(effects) => effects,
            Err(_) => return,
        },
    };
    let sent_on = effects.steps.contains(&BenchEffect::SetDisplaysOn);
    bench.execute(effects, notifications);
    if sent_on {
        notifications.notify();
    }
}

fn run_worker(
    launch: Launch,
    inner: Arc<Mutex<Snapshot>>,
    control: Receiver<Control>,
    notifications: Arc<NotificationRegistry>,
    latch: Arc<EventLatch>,
    replay_analysis_events: Arc<Mutex<VecDeque<ReplayAnalysisEvent>>>,
    bench: BenchSharedArcs,
) {
    use std::os::unix::process::CommandExt;

    let native_shutdown = launch
        .program
        .file_name()
        .is_some_and(|name| name == "capture_native" || name == "capture_replay");
    let mut command = Command::new(&launch.program);
    command
        .args(&launch.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            set(&inner, &notifications, |snapshot| {
                snapshot.phase = Phase::Error;
                snapshot.message = format!("Could not start {}: {error}", launch.program.display());
                snapshot
                    .session_errors
                    .push(SessionDiagnostic::from_terminal(
                        snapshot.source,
                        &snapshot.message,
                    ));
            });
            return;
        }
    };
    let process_id = child.id();
    let process_id_text = process_id.to_string();
    let mut child_stdin = match child.stdin.take() {
        Some(stdin) => match ControlPipe::new(stdin) {
            Ok(input) => input,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                set(&inner, &notifications, |snapshot| {
                    snapshot.phase = Phase::Error;
                    snapshot.message = format!("Could not configure capture control pipe: {error}");
                });
                return;
            }
        },
        None => {
            let _ = child.kill();
            let _ = child.wait();
            set(&inner, &notifications, |snapshot| {
                snapshot.phase = Phase::Error;
                snapshot.message = "Capture control pipe was not created".into();
            });
            return;
        }
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        set(&inner, &notifications, |snapshot| {
            snapshot.phase = Phase::Error;
            snapshot.message = "Capture stdout pipe was not created".into();
        });
        return;
    };
    let Some(stderr) = child.stderr.take() else {
        let _ = child.kill();
        let _ = child.wait();
        set(&inner, &notifications, |snapshot| {
            snapshot.phase = Phase::Error;
            snapshot.message = "Capture stderr pipe was not created".into();
        });
        return;
    };
    let output_state = Arc::new(Mutex::new(ReaderState::default()));
    let stdout_state = Arc::clone(&output_state);
    let stdout_latch = Arc::clone(&latch);
    let stdout_replay_analysis_events = Arc::clone(&replay_analysis_events);
    let stdout_thread = thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut sequence = 0;
        loop {
            match capture_protocol::read_message(&mut reader, &mut sequence) {
                Ok(Some(Ok(capture_protocol::Message::Frame(frame)))) => {
                    match PreviewFrame::make_image(&frame.pixels, frame.width, frame.height) {
                        Some((image, positive_count, negative_count)) => {
                            let mut state = stdout_state
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            state.frame = Some(PreviewFrame {
                                sequence: frame.sequence,
                                sensor_clock_us: frame.sensor_clock_us,
                                positive_count,
                                negative_count,
                                image,
                                sensor_width: frame.sensor_width,
                                sensor_height: frame.sensor_height,
                            });
                        }
                        None => {
                            let mut state = stdout_state
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            state.error = Some(format!(
                                "preview frame {} pixels do not match {}x{}",
                                frame.sequence, frame.width, frame.height
                            ));
                        }
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::Ready {
                    source: ready_source,
                    device,
                    ..
                }))) => {
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.camera = MessageReceived::from_received(
                            ready_source == capture_protocol::Source::Camera && device.is_some(),
                        );
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::DeviceCapabilities(capabilities)))) => {
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.device_capabilities = Some(capabilities);
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::ConfigurationState(configuration)))) => {
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.configuration_state = Some(*configuration);
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::ReplayAnalysisReady(ready)))) => {
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.replay_analysis_ready = Some(ready);
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::ReplayAnalysisProgressEvent(progress)))) => {
                    queue_replay_analysis_event(
                        &stdout_replay_analysis_events,
                        ReplayAnalysisEvent::Progress(progress),
                    );
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::ReplayAnalysisResult(result)))) => {
                    if let crate::replay_analysis_ui::ReplayAnalysisOutcome::Applied {
                        snapshot,
                        ..
                    } = &result.outcome
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        match state.replay_analysis_ready.as_mut() {
                            Some(ready) if ready.generation == result.generation => {
                                ready.snapshot = snapshot.clone();
                            }
                            Some(_) => {}
                            None => {
                                state.replay_analysis_ready = Some(ReplayAnalysisReady {
                                    generation: result.generation,
                                    snapshot: snapshot.clone(),
                                });
                            }
                        }
                    }
                    queue_replay_analysis_event(
                        &stdout_replay_analysis_events,
                        ReplayAnalysisEvent::Result(Box::new(result)),
                    );
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::HotPixelBaselineReport(report)))) => {
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if state.hot_pixel_reports.len() >= 8 {
                            state.hot_pixel_reports.pop_front();
                        }
                        state.hot_pixel_reports.push_back(report);
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::Piezo(batch)))) => {
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        for sample in &batch.samples {
                            state.piezo_builder.push(sample);
                        }
                        state.piezo_dirty = true;
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::Diagnostics(diagnostics)))) => {
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if let Some(total) = diagnostics.acquisition.total_events {
                            state.total_events = state.total_events.max(total);
                        }
                        accept_worker_diagnostics(&mut state, *diagnostics);
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::Error { category, message }))) => {
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.push_session_error(&category, &message);
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(capture_protocol::Message::Finished {
                    total_events,
                    error,
                    ..
                }))) => {
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.finished = MessageReceived::Received;
                        state.total_events = state.total_events.max(total_events);
                        if let Some(error) = error {
                            state.push_session_error("worker_exit", &error);
                        }
                    }
                    stdout_latch.signal(WakeReason::StdoutState);
                }
                Ok(Some(Ok(_))) => stdout_latch.signal(WakeReason::StdoutState),
                Ok(Some(Err(error))) => {
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.error = Some(error.to_string());
                        state.stdout = PipeState::Closed;
                    }
                    stdout_latch.signal(WakeReason::StdoutEof);
                    break;
                }
                Ok(None) => {
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.stdout = PipeState::Closed;
                    }
                    stdout_latch.signal(WakeReason::StdoutEof);
                    break;
                }
                Err(error) => {
                    {
                        let mut state = stdout_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.error = Some(format!("capture protocol read failed: {error}"));
                        state.stdout = PipeState::Closed;
                    }
                    stdout_latch.signal(WakeReason::StdoutEof);
                    break;
                }
            }
        }
    });
    let stderr_state = Arc::clone(&output_state);
    let stderr_latch = Arc::clone(&latch);
    let stderr_thread = thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut line = Vec::with_capacity(513);
        loop {
            use std::io::Read;
            line.clear();
            match (&mut reader).take(513).read_until(b'\n', &mut line) {
                Ok(0) => break,
                Ok(_) => {
                    {
                        let mut state = stderr_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.push_stderr(String::from_utf8_lossy(&line).trim_end());
                    }
                    stderr_latch.signal(WakeReason::Stderr);
                }
                Err(error) => {
                    {
                        let mut state = stderr_state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.push_stderr(&format!("stderr read failed: {error}"));
                    }
                    stderr_latch.signal(WakeReason::Stderr);
                    break;
                }
            }
        }
        {
            let mut state = stderr_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.stderr_pipe = PipeState::Closed;
        }
        stderr_latch.signal(WakeReason::StderrEof);
    });
    let child_status = Arc::new(Mutex::new(None));
    let waiter_status = Arc::clone(&child_status);
    let waiter_latch = Arc::clone(&latch);
    let child_thread = thread::spawn(move || {
        let status = child.wait().map_err(|error| error.to_string());
        let mut slot = waiter_status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *slot = Some(status);
        waiter_latch.signal(WakeReason::ChildExit);
    });
    let (watchdog_cancel, watchdog_cancel_rx) = mpsc::channel();
    let mut watchdog_cancel_rx = Some(watchdog_cancel_rx);
    let mut stop_watchdog = None;
    let start = Instant::now();
    let mut stopping = false;
    let mut operator_stop_requested = false;
    let mut stop_timed_out = false;
    let mut exit = None;
    let mut stdout_eof = false;
    let mut stderr_eof = false;
    let mut total_events = 0u64;
    let mut last_rate_events = 0u64;
    let mut last_rate_at = start;
    let mut stderr_text = String::new();
    let mut protocol_error = None;
    let mut finished_received = false;
    let mut hot_pixel_stop_sent = None;
    set(&inner, &notifications, |snapshot| {
        snapshot.phase = Phase::Running;
        snapshot.message = "Running".into();
    });

    loop {
        let Some(reasons) = latch.wait(None) else {
            set(&inner, &notifications, |snapshot| {
                snapshot.phase = Phase::Error;
                snapshot.message = "capture event wait returned without a pending event".into();
            });
            break;
        };
        if WakeReason::Control.present(reasons) {
            loop {
                match control.try_recv() {
                    Ok(Control::Stop) => {
                        operator_stop_requested = true;
                        request_stop(StopRequest {
                            child_pid: &process_id_text,
                            shutdown_input: (native_shutdown && exit.is_none())
                                .then_some(&mut child_stdin),
                            inner: &inner,
                            notifications: &notifications,
                            latch: &latch,
                            watchdog_cancel: &mut watchdog_cancel_rx,
                            stop_watchdog: &mut stop_watchdog,
                            stopping: &mut stopping,
                            stderr_text: &mut stderr_text,
                            message: "Stopping and flushing…",
                        });
                    }
                    Ok(Control::Command(kind, path, accumulation_ms)) => {
                        let bytes = capture_protocol::encode_command(kind, &path, accumulation_ms);
                        if let Err(error) = child_stdin.send(&bytes) {
                            append_limited(
                                &mut stderr_text,
                                &format!("command write failed: {error}\n"),
                            );
                            set(&inner, &notifications, |snapshot| {
                                snapshot.message = format!("{} command failed", kind.label());
                                snapshot.control_delivery_failure =
                                    Some(ControlDeliveryFailure::new(kind, &error));
                            });
                        } else {
                            set(&inner, &notifications, |snapshot| {
                                snapshot.control_delivery_failure = None;
                            });
                        }
                    }
                    Ok(Control::Configuration(bytes, generation, request_id)) => {
                        if let Err(error) = child_stdin.send(&bytes) {
                            let message = format!("configuration request delivery failed: {error}");
                            append_limited(&mut stderr_text, &format!("{message}\n"));
                            set(&inner, &notifications, |snapshot| {
                                fail_pending_configuration(
                                    snapshot,
                                    (generation, request_id),
                                    &message,
                                );
                                snapshot.message = message.clone();
                            });
                        }
                    }
                    Ok(Control::StartRecording(bytes)) => {
                        if let Err(error) = child_stdin.send(&bytes) {
                            let message = format!(
                                "Recording start delivery failed: {error}. Stop the source before editing context or retrying."
                            );
                            append_limited(&mut stderr_text, &format!("{message}\n"));
                            set(&inner, &notifications, |snapshot| {
                                snapshot.message = message.clone();
                                snapshot.session_errors.push(SessionDiagnostic::from_worker(
                                    "recording_start_delivery",
                                    &message,
                                ));
                                if snapshot.session_errors.len() > MAX_SESSION_DIAGNOSTICS {
                                    snapshot.session_errors.remove(0);
                                }
                            });
                        }
                    }
                    Ok(Control::HotPixelBaseline(bytes, generation)) => {
                        if let Err(error) = child_stdin.send(&bytes) {
                            let message =
                                format!("hot-pixel baseline command delivery failed: {error}");
                            append_limited(&mut stderr_text, &format!("{message}\n"));
                            set(&inner, &notifications, |snapshot| {
                                fail_hot_pixel_request(snapshot, generation, &message);
                                snapshot.message = message.clone();
                            });
                        }
                    }
                    Ok(Control::ReplayAnalysis(bytes, generation, request_id)) => {
                        if let Err(error) = child_stdin.send(&bytes) {
                            let message =
                                format!("replay-analysis request delivery failed: {error}");
                            queue_replay_analysis_event(
                                &replay_analysis_events,
                                ReplayAnalysisEvent::Result(Box::new(ReplayAnalysisResult {
                                    generation: crate::replay_analysis_ui::ReplaySessionGeneration(
                                        generation,
                                    ),
                                    request_id: crate::replay_analysis_ui::ReplayRequestId(
                                        request_id,
                                    ),
                                    outcome:
                                        crate::replay_analysis_ui::ReplayAnalysisOutcome::Rejected(
                                            message.clone(),
                                        ),
                                })),
                            );
                            append_limited(&mut stderr_text, &format!("{message}\n"));
                            set(&inner, &notifications, |snapshot| {
                                snapshot.message = message;
                            });
                        }
                    }
                    Ok(Control::ReplayExportCancel(bytes, generation, request_id)) => {
                        if let Err(error) = child_stdin.send(&bytes) {
                            let message =
                                format!("replay export cancellation delivery failed: {error}");
                            queue_replay_analysis_event(
                                &replay_analysis_events,
                                ReplayAnalysisEvent::Result(Box::new(ReplayAnalysisResult {
                                    generation: crate::replay_analysis_ui::ReplaySessionGeneration(
                                        generation,
                                    ),
                                    request_id: crate::replay_analysis_ui::ReplayRequestId(
                                        request_id,
                                    ),
                                    outcome:
                                        crate::replay_analysis_ui::ReplayAnalysisOutcome::Rejected(
                                            message.clone(),
                                        ),
                                })),
                            );
                            append_limited(&mut stderr_text, &format!("{message}\n"));
                            set(&inner, &notifications, |snapshot| {
                                snapshot.message = message;
                            });
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        operator_stop_requested = true;
                        if !stopping {
                            request_stop(StopRequest {
                                child_pid: &process_id_text,
                                shutdown_input: (native_shutdown && exit.is_none())
                                    .then_some(&mut child_stdin),
                                inner: &inner,
                                notifications: &notifications,
                                latch: &latch,
                                watchdog_cancel: &mut watchdog_cancel_rx,
                                stop_watchdog: &mut stop_watchdog,
                                stopping: &mut stopping,
                                stderr_text: &mut stderr_text,
                                message: "Closing session…",
                            });
                        }
                        break;
                    }
                }
            }
        }
        if WakeReason::Shutdown.present(reasons) && !stopping {
            operator_stop_requested = true;
            request_stop(StopRequest {
                child_pid: &process_id_text,
                shutdown_input: (native_shutdown && exit.is_none()).then_some(&mut child_stdin),
                inner: &inner,
                notifications: &notifications,
                latch: &latch,
                watchdog_cancel: &mut watchdog_cancel_rx,
                stop_watchdog: &mut stop_watchdog,
                stopping: &mut stopping,
                stderr_text: &mut stderr_text,
                message: "Closing session…",
            });
        }
        if WakeReason::StopWatchdog.present(reasons) && stopping && !stop_timed_out {
            let group = if native_shutdown {
                process_id.to_string()
            } else {
                format!("-{process_id}")
            };
            let signal = if native_shutdown { "USR1" } else { "KILL" };
            match Command::new("/bin/kill")
                .args(["-s", signal, &group])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
            {
                Ok(status) if status.success() => {}
                Ok(status) => set(&inner, &notifications, |snapshot| {
                    snapshot.stderr = format!(
                        "{}\ncapture stop watchdog signal {signal} exited with {status}",
                        snapshot.stderr
                    );
                }),
                Err(error) => set(&inner, &notifications, |snapshot| {
                    snapshot.stderr = format!(
                        "{}\ncapture stop watchdog signal {signal} failed: {error}",
                        snapshot.stderr
                    );
                }),
            }
            stop_timed_out = true;
        }
        if WakeReason::ChildExit.present(reasons)
            && let Some(status) = child_status
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
        {
            exit = Some(status);
            if !stopping {
                request_stop(StopRequest {
                    child_pid: &process_id_text,
                    shutdown_input: (native_shutdown && exit.is_none()).then_some(&mut child_stdin),
                    inner: &inner,
                    notifications: &notifications,
                    latch: &latch,
                    watchdog_cancel: &mut watchdog_cancel_rx,
                    stop_watchdog: &mut stop_watchdog,
                    stopping: &mut stopping,
                    stderr_text: &mut stderr_text,
                    message: "Closing child processes…",
                });
            }
        }

        let mut protocol_failure = None;
        {
            let mut state = output_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            finished_received |= state.finished.is_received();
            if let Some(frame) = state.frame.take() {
                set(&inner, &notifications, |snapshot| {
                    snapshot.frame = Some(Arc::new(frame));
                });
            }
            if state.piezo_dirty {
                state.piezo_dirty = false;
                if let Some(frame) = state.piezo_builder.publish() {
                    set(&inner, &notifications, |snapshot| {
                        snapshot.piezo_frame = Some(frame);
                    });
                }
            }
            if let Some(diagnostics) = state.diagnostics.take() {
                let rate = diagnostics.acquisition.total_rate_hz;
                let output_bytes = diagnostics.recording.bytes_written;
                let new_recording_phase = diagnostics.recording.phase;
                let prior_recording_phase = inner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .diagnostics
                    .as_ref()
                    .and_then(|current| current.recording.phase);
                set(&inner, &notifications, |snapshot| {
                    reconcile_recording_context(snapshot, &diagnostics.recording);
                    snapshot.diagnostics = Some(diagnostics);
                    if launch.telemetry && rate.is_some() {
                        snapshot.event_rate = rate;
                    }
                    if let Some(bytes) = output_bytes {
                        snapshot.output_bytes = bytes;
                    }
                });
                let was_recording_active = matches!(
                    prior_recording_phase,
                    Some(
                        capture_protocol::wire::RecordingPhase::Starting
                            | capture_protocol::wire::RecordingPhase::Recording
                            | capture_protocol::wire::RecordingPhase::Flushing
                    )
                );
                let recording_finished = matches!(
                    new_recording_phase,
                    Some(
                        capture_protocol::wire::RecordingPhase::Completed
                            | capture_protocol::wire::RecordingPhase::Idle
                            | capture_protocol::wire::RecordingPhase::Failed
                    )
                );
                if was_recording_active && recording_finished {
                    restore_bench_displays(&bench, &notifications);
                }
            }
            if let Some(configuration) = state.configuration_state.take() {
                set(&inner, &notifications, |snapshot| {
                    if let Err(error) = accept_configuration_state(snapshot, configuration) {
                        snapshot.configuration_error = Some(error);
                    }
                });
            }
            if !state.hot_pixel_reports.is_empty() {
                let reports = std::mem::take(&mut state.hot_pixel_reports);
                set(&inner, &notifications, |snapshot| {
                    for report in reports {
                        accept_hot_pixel_baseline_report(snapshot, report);
                    }
                });
            }
            if let Some(ready) = state.replay_analysis_ready.take() {
                set(&inner, &notifications, |snapshot| {
                    if snapshot.source == Some(capture_protocol::Source::Replay) {
                        snapshot.replay_analysis_ready = Some(ready);
                    }
                });
            }
            if let Some(capabilities) = state.device_capabilities.take() {
                set(&inner, &notifications, |snapshot| {
                    snapshot.device_capabilities = Some(capabilities);
                });
            }
            if state.camera.is_received() {
                set(&inner, &notifications, |snapshot| {
                    snapshot.camera_ready = true
                });
            }
            total_events = total_events.max(state.total_events);
            if !state.session_errors.is_empty() {
                let mut session_errors = inner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .session_errors
                    .clone();
                while let Some(diagnostic) = state.session_errors.pop_front() {
                    if !session_errors.iter().any(|existing| {
                        existing.category == diagnostic.category
                            && existing.detail == diagnostic.detail
                    }) {
                        if session_errors.len() == MAX_SESSION_DIAGNOSTICS {
                            session_errors.remove(0);
                        }
                        session_errors.push(diagnostic);
                    }
                }
                set(&inner, &notifications, |snapshot| {
                    snapshot.session_errors = session_errors;
                });
            }
            let stderr = std::mem::take(&mut state.stderr);
            append_limited(&mut stderr_text, &stderr);
            stdout_eof |= state.stdout.is_closed();
            stderr_eof |= state.stderr_pipe.is_closed();
            if let Some(error) = state.error.take() {
                protocol_error = Some(error.clone());
                protocol_failure = Some(error);
            }
        }
        if let Some(error) = protocol_failure
            && !stopping
        {
            request_stop(StopRequest {
                child_pid: &process_id_text,
                shutdown_input: (native_shutdown && exit.is_none()).then_some(&mut child_stdin),
                inner: &inner,
                notifications: &notifications,
                latch: &latch,
                watchdog_cancel: &mut watchdog_cancel_rx,
                stop_watchdog: &mut stop_watchdog,
                stopping: &mut stopping,
                stderr_text: &mut stderr_text,
                message: &format!("stdout protocol error: {error}"),
            });
        }
        if launch.telemetry && total_events > last_rate_events {
            let elapsed = last_rate_at.elapsed().as_secs_f64();
            if elapsed > 0.0 {
                let rate = total_events.saturating_sub(last_rate_events) as f64 / elapsed;
                set(&inner, &notifications, |snapshot| {
                    snapshot.event_rate = Some(rate);
                });
            }
            last_rate_events = total_events;
            last_rate_at = Instant::now();
        }
        let current_stderr = stderr_text.clone();
        set(&inner, &notifications, |snapshot| {
            snapshot.elapsed = start.elapsed();
            snapshot.total_events = total_events;
            if !current_stderr.is_empty() {
                snapshot.stderr = current_stderr;
            }
            if snapshot.phase == Phase::Starting {
                snapshot.phase = Phase::Running;
                snapshot.message = "Running".into();
            }
        });
        let pending_hot_pixel_stop = if stopping {
            None
        } else {
            inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .hot_pixel
                .cancellation()
                .map(|cancellation| cancellation.generation)
        };
        if let Some(generation) = pending_hot_pixel_stop
            && hot_pixel_stop_sent != Some(generation)
        {
            hot_pixel_stop_sent = Some(generation);
            match encode_hot_pixel_stop(generation) {
                Ok(bytes) => {
                    if let Err(error) = child_stdin.send(&bytes) {
                        append_limited(
                            &mut stderr_text,
                            &format!("hot-pixel stop delivery failed: {error}\n"),
                        );
                    }
                }
                Err(error) => append_limited(&mut stderr_text, &format!("{error}\n")),
            }
        }
        if exit.is_some() && stdout_eof && stderr_eof {
            let _ = watchdog_cancel.send(());
            break;
        }
    }

    let _ = stdout_thread.join();
    let _ = stderr_thread.join();
    let _ = child_thread.join();
    if let Some(watchdog) = stop_watchdog {
        let _ = watchdog.join();
    }
    let bytes = if native_shutdown || launch.output.as_os_str().is_empty() {
        0
    } else {
        match std::fs::metadata(&launch.output) {
            Ok(metadata) => metadata.len(),
            Err(error) => {
                set(&inner, &notifications, |snapshot| {
                    snapshot.stderr = format!(
                        "{}\ncapture output metadata is unavailable: {error}",
                        snapshot.stderr
                    );
                });
                0
            }
        }
    };
    let final_status = match exit {
        Some(status) => status,
        None => {
            set(&inner, &notifications, |snapshot| {
                snapshot.phase = Phase::Error;
                snapshot.completion_reason = Some(CompletionReason::Failed);
                snapshot.message = "capture child exited without an observable status".into();
            });
            return;
        }
    };
    let bytes = if native_shutdown || launch.output.as_os_str().is_empty() {
        let snapshot = inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        snapshot
            .diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.recording.bytes_written)
            .unwrap_or(snapshot.output_bytes)
    } else {
        bytes
    };
    let final_stderr = stderr_text;
    let final_events = total_events;
    let has_session_errors = !inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .session_errors
        .is_empty();
    let completion_missing = !finished_received;
    match final_status {
        Ok(status) => {
            let phase = if protocol_error.is_some()
                || completion_missing
                || has_session_errors
                || !status.success()
                || stop_timed_out
            {
                Phase::Error
            } else {
                Phase::Completed
            };
            let message = if let Some(error) = protocol_error {
                format!("stdout protocol error: {error}")
            } else if stop_timed_out && native_shutdown {
                "Cleanup timed out; child processes stopped; pending recording completion is unconfirmed".into()
            } else if stop_timed_out {
                "Stop timed out; child processes were killed; pending recording completion is unconfirmed".into()
            } else if completion_missing && status.success() && native_shutdown {
                "Capture exited without a cleanup acknowledgement; pending recording is incomplete or unconfirmed".into()
            } else if completion_missing && status.success() {
                "Capture exited without a session completion acknowledgement; pending recording is incomplete or unconfirmed".into()
            } else if has_session_errors {
                format!(
                    "Capture ended with reported errors; process exited with {status}; child processes stopped"
                )
            } else if stopping && status.success() {
                "Completed; output flushed and process stopped".into()
            } else if status.success() {
                "Completed".into()
            } else {
                format!("Process exited with {status}")
            };
            let phase_is_error = phase == Phase::Error;
            let completion_reason = completion_reason_for(&phase, operator_stop_requested);
            set(&inner, &notifications, |snapshot| {
                if let Some(request) = snapshot.pending_configuration_request {
                    let configuration_error = format!(
                        "camera worker exited before configuration request {} returned: {}",
                        request.1, message
                    );
                    fail_pending_configuration(snapshot, request, &configuration_error);
                }
                snapshot.output_bytes = bytes;
                snapshot.total_events = final_events;
                snapshot.replay_analysis_ready = None;
                snapshot.phase = phase;
                snapshot.completion_reason = completion_reason;
                snapshot.recording_context_locked = false;
                snapshot.message = message;
                if phase_is_error {
                    fail_unconfirmed_recording(snapshot);
                }
                snapshot.stderr = final_stderr.chars().take(STDERR_LIMIT).collect();
                if phase_is_error && snapshot.session_errors.is_empty() {
                    snapshot
                        .session_errors
                        .push(SessionDiagnostic::from_terminal(
                            snapshot.source,
                            &snapshot.message,
                        ));
                }
            });
        }
        Err(error) => {
            set(&inner, &notifications, |snapshot| {
                if let Some(request) = snapshot.pending_configuration_request {
                    let configuration_error = format!(
                        "camera worker could not be reaped before configuration request {} returned: {error}",
                        request.1
                    );
                    fail_pending_configuration(snapshot, request, &configuration_error);
                }
                snapshot.output_bytes = bytes;
                snapshot.total_events = final_events;
                snapshot.replay_analysis_ready = None;
                snapshot.phase = Phase::Error;
                snapshot.completion_reason = Some(CompletionReason::Failed);
                snapshot.recording_context_locked = false;
                snapshot.message = format!("Could not reap child: {error}");
                fail_unconfirmed_recording(snapshot);
                snapshot.stderr = final_stderr.chars().take(STDERR_LIMIT).collect();
                if snapshot.session_errors.is_empty() {
                    snapshot
                        .session_errors
                        .push(SessionDiagnostic::from_terminal(
                            snapshot.source,
                            &snapshot.message,
                        ));
                }
            });
        }
    }
}

fn fail_unconfirmed_recording(snapshot: &mut Snapshot) {
    let Some(recording) = snapshot
        .diagnostics
        .as_mut()
        .map(|value| &mut value.recording)
    else {
        return;
    };
    fail_unconfirmed_recording_state(recording);
}

fn fail_unconfirmed_recording_state(recording: &mut capture_protocol::RecordingDiagnostics) {
    if recording.phase == Some(capture_protocol::wire::RecordingPhase::Completed)
        && recording.finalized
    {
        return;
    }
    if recording.path.is_some()
        || matches!(
            recording.phase,
            Some(
                capture_protocol::wire::RecordingPhase::Starting
                    | capture_protocol::wire::RecordingPhase::Recording
                    | capture_protocol::wire::RecordingPhase::Flushing
            )
        )
    {
        recording.phase = Some(capture_protocol::wire::RecordingPhase::Failed);
        recording.outcome = capture_protocol::wire::RecordingOutcome::AbortedIncomplete;
        recording.finalized = false;
        recording.error.get_or_insert_with(|| "capture cleanup ended before recording finalization, sync and close were acknowledged; retained data is incomplete or unconfirmed".into());
    }
}

#[cfg(test)]
#[path = "process_supervisor/cleanup_tests.rs"]
mod cleanup_tests;

#[cfg(test)]
#[path = "process_supervisor/recording_context_tests.rs"]
mod recording_context_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        path::Path,
        time::{Duration, SystemTime, UNIX_EPOCH},
    };
    fn launch(args: &[&str], output: PathBuf) -> Launch {
        let worker = worker();
        let worker_text = worker.to_string_lossy();
        let args = args
            .iter()
            .filter(|argument| **argument != worker_text.as_ref())
            .map(|argument| (*argument).to_owned())
            .collect();
        Launch {
            program: worker,
            args,
            output,
            telemetry: true,
        }
    }
    fn worker() -> PathBuf {
        crate::backend_paths::native_replay_worker()
    }

    #[test]
    #[ignore = "requires a connected event camera"]
    fn live_calibration_only_reaches_completed_with_real_camera() {
        let supervisor = Supervisor::new();
        supervisor
            .start_source(
                Launch {
                    program: crate::backend_paths::native_worker(),
                    args: vec![
                        "camera".into(),
                        "--accumulation-ms".into(),
                        "50".into(),
                        "--preview-fps".into(),
                        "120".into(),
                    ],
                    output: PathBuf::new(),
                    telemetry: true,
                },
                Some(capture_protocol::Source::Camera),
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let snapshot = supervisor.snapshot();
            if snapshot.phase == Phase::Running
                && snapshot.camera_ready
                && snapshot.device_capabilities.is_some()
                && snapshot.configuration_state.is_some()
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "camera did not become ready: {snapshot:?}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("calibration-only.mcap");
        supervisor
            .start_calibrated_recording(
                destination.display().to_string(),
                50,
                HotPixelMaskSelection::Detected,
                true,
                false,
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(45);
        loop {
            let state = supervisor.calibrated_recording();
            eprintln!(
                "calibration stage {:?} hot_pixel={:?} awaiting={:?} error={:?}",
                state.stage(),
                supervisor
                    .snapshot()
                    .hot_pixel
                    .latest_report
                    .as_ref()
                    .map(|report| report.status),
                supervisor.snapshot().hot_pixel.awaiting_generation(),
                supervisor.snapshot().hot_pixel.failure_message()
            );
            if let Some(failure) = state.failure() {
                panic!("{}", failure.copy());
            }
            if state.stage() == CalibratedRecordingStage::Completed {
                break;
            }
            assert!(Instant::now() < deadline, "calibration timed out");
            supervisor.advance_calibrated_recording();
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(
            supervisor.calibrated_recording().stage(),
            CalibratedRecordingStage::Completed
        );
        supervisor.stop();
    }

    #[test]
    fn completion_reason_separates_natural_end_from_operator_stop_and_failure() {
        assert_eq!(
            completion_reason_for(&Phase::Completed, false),
            Some(CompletionReason::NaturalEnd)
        );
        assert_eq!(
            completion_reason_for(&Phase::Completed, true),
            Some(CompletionReason::OperatorStop)
        );
        assert_eq!(
            completion_reason_for(&Phase::Error, false),
            Some(CompletionReason::Failed)
        );
        for phase in [
            Phase::Idle,
            Phase::Starting,
            Phase::Running,
            Phase::Stopping,
        ] {
            assert_eq!(completion_reason_for(&phase, false), None);
        }
    }

    #[test]
    fn texture_keeps_sparse_positive_and_negative_pixels() {
        let (image, positive, negative) =
            PreviewFrame::make_image(&[0, 1, 0, 2, 0, 0], 3, 2).expect("valid test image");
        assert_eq!((positive, negative), (1, 1));
        let bytes = image.as_bytes(0).unwrap();
        assert_eq!(bytes.len(), 24);
        assert_eq!(&bytes[4..8], &[255, 205, 0, 255]);
        assert_eq!(&bytes[12..16], &[0, 184, 255, 255]);
        assert_eq!(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[0..3] == [255, 205, 0])
                .count(),
            1
        );
        assert_eq!(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[0..3] == [0, 184, 255])
                .count(),
            1
        );
    }
    fn wait(s: &Supervisor, phase: Phase) -> Snapshot {
        let subscription = s.subscribe();
        wait_for_event(
            s,
            &subscription,
            Instant::now() + Duration::from_secs(8),
            |snapshot| snapshot.phase == phase,
            "supervisor did not reach the requested phase",
        )
    }
    fn wait_frame(s: &Supervisor) {
        let subscription = s.subscribe();
        wait_for_synthetic_ready(s, &subscription);
        let snapshot = wait_for_event(
            s,
            &subscription,
            Instant::now() + Duration::from_secs(5),
            |snapshot| {
                snapshot.frame.is_some()
                    || matches!(snapshot.phase, Phase::Error | Phase::Completed)
            },
            "binary frame handshake timed out after acknowledged source startup",
        );
        assert!(snapshot.frame.is_some(), "{snapshot:?}");
    }

    fn wait_for_event(
        supervisor: &Supervisor,
        subscription: &SnapshotSubscription,
        deadline: Instant,
        predicate: impl Fn(&Snapshot) -> bool,
        message: &str,
    ) -> Snapshot {
        loop {
            let snapshot = supervisor.snapshot();
            if predicate(&snapshot) {
                return snapshot;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "{message}: {snapshot:?}");
            assert!(
                subscription.wait_timeout(remaining),
                "{message}: {snapshot:?}"
            );
        }
    }

    fn wait_for_initial_configuration(
        supervisor: &Supervisor,
        subscription: &SnapshotSubscription,
    ) -> Snapshot {
        let ready = wait_for_event(
            supervisor,
            subscription,
            Instant::now() + Duration::from_secs(30),
            |snapshot| {
                snapshot
                    .configuration_state
                    .as_ref()
                    .is_some_and(|state| state.session_generation > 0)
                    || matches!(snapshot.phase, Phase::Completed | Phase::Error)
            },
            "worker did not publish its startup identity",
        );
        assert!(
            ready
                .configuration_state
                .as_ref()
                .is_some_and(|state| state.session_generation > 0),
            "worker exited without its startup identity: {ready:?}"
        );
        ready
    }

    fn wait_for_synthetic_ready(supervisor: &Supervisor, subscription: &SnapshotSubscription) {
        let ready = wait_for_initial_configuration(supervisor, subscription);
        assert!(
            ready
                .configuration_state
                .as_ref()
                .unwrap()
                .session_generation
                > 0,
            "worker must acknowledge its own initial configuration"
        );
        assert_eq!(ready.phase, Phase::Running, "{ready:?}");
    }

    fn advance_synthetic_until_recorded(
        supervisor: &Supervisor,
        subscription: &SnapshotSubscription,
    ) -> capture_protocol::RecordingDiagnostics {
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut previous_events = supervisor.snapshot().total_events;
        loop {
            supervisor
                .command(UiCommand::ResumePreview, String::new(), 50)
                .unwrap();
            let progressed = wait_for_event(
                supervisor,
                subscription,
                deadline,
                |snapshot| snapshot.total_events > previous_events,
                "synthetic worker did not release another event batch",
            );
            previous_events = progressed.total_events;
            if let Some(recording) = progressed
                .diagnostics
                .as_ref()
                .map(|diagnostics| &diagnostics.recording)
                .filter(|recording| recording.events_written.is_some_and(|count| count > 0))
            {
                return recording.clone();
            }
        }
    }

    fn frame_message(sequence: u64, pixels: &[u8]) -> Vec<u8> {
        let mut builder = flatbuffers::FlatBufferBuilder::new();
        let pixels = builder.create_vector(pixels);
        let frame = capture_protocol::wire::Frame::create(
            &mut builder,
            &capture_protocol::wire::FrameArgs {
                sequence,
                width: 2,
                height: 1,
                sensor_width: 2,
                sensor_height: 1,
                sensor_clock_us: sequence,
                pixels: Some(pixels),
            },
        );
        let envelope = capture_protocol::wire::Envelope::create(
            &mut builder,
            &capture_protocol::wire::EnvelopeArgs {
                version: 1,
                payload_type: capture_protocol::wire::Payload::Frame,
                payload: Some(frame.as_union_value()),
            },
        );
        builder.finish_size_prefixed(envelope, Some("PCAP"));
        builder.finished_data().to_vec()
    }

    fn error_message(category: &str, message: &str) -> Vec<u8> {
        let mut builder = flatbuffers::FlatBufferBuilder::new();
        let category = builder.create_string(category);
        let message = builder.create_string(message);
        let error = capture_protocol::wire::SessionError::create(
            &mut builder,
            &capture_protocol::wire::SessionErrorArgs {
                category: Some(category),
                message: Some(message),
            },
        );
        let envelope = capture_protocol::wire::Envelope::create(
            &mut builder,
            &capture_protocol::wire::EnvelopeArgs {
                version: 1,
                payload_type: capture_protocol::wire::Payload::SessionError,
                payload: Some(error.as_union_value()),
            },
        );
        builder.finish_size_prefixed(envelope, Some("PCAP"));
        builder.finished_data().to_vec()
    }

    fn finished_message(total_events: u64) -> Vec<u8> {
        let mut builder = flatbuffers::FlatBufferBuilder::new();
        let finished = capture_protocol::wire::SessionFinished::create(
            &mut builder,
            &capture_protocol::wire::SessionFinishedArgs {
                total_events,
                elapsed_seconds: 0.1,
                error: None,
            },
        );
        let envelope = capture_protocol::wire::Envelope::create(
            &mut builder,
            &capture_protocol::wire::EnvelopeArgs {
                version: 1,
                payload_type: capture_protocol::wire::Payload::SessionFinished,
                payload: Some(finished.as_union_value()),
            },
        );
        builder.finish_size_prefixed(envelope, Some("PCAP"));
        builder.finished_data().to_vec()
    }

    fn diagnostics_message(phase: capture_protocol::wire::RecordingPhase, path: &str) -> Vec<u8> {
        diagnostics_message_tagged(
            1,
            1,
            capture_protocol::wire::RecordingOutcome::Unknown,
            phase,
            path,
        )
    }

    fn diagnostics_message_tagged(
        generation: u64,
        sequence: u64,
        outcome: capture_protocol::wire::RecordingOutcome,
        phase: capture_protocol::wire::RecordingPhase,
        path: &str,
    ) -> Vec<u8> {
        let mut builder = flatbuffers::FlatBufferBuilder::new();
        let path = builder.create_string(path);
        let recording = capture_protocol::wire::RecordingDiagnostics::create(
            &mut builder,
            &capture_protocol::wire::RecordingDiagnosticsArgs {
                phase,
                path: Some(path),
                finalized: false,
                outcome,
                ..Default::default()
            },
        );
        let diagnostics = capture_protocol::wire::Diagnostics::create(
            &mut builder,
            &capture_protocol::wire::DiagnosticsArgs {
                recording: Some(recording),
                session_generation: generation,
                diagnostic_sequence: sequence,
                ..Default::default()
            },
        );
        let envelope = capture_protocol::wire::Envelope::create(
            &mut builder,
            &capture_protocol::wire::EnvelopeArgs {
                version: 1,
                payload_type: capture_protocol::wire::Payload::Diagnostics,
                payload: Some(diagnostics.as_union_value()),
            },
        );
        builder.finish_size_prefixed(envelope, Some("PCAP"));
        builder.finished_data().to_vec()
    }

    static NEXT_FIXTURE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn fixture_program() -> PathBuf {
        let root = std::env::var_os("PROPHESEE_SOURCE_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
        root.join("target").join("debug").join("supervisor_fixture")
    }

    fn fixture_file(bytes: &[u8]) -> PathBuf {
        let sequence = NEXT_FIXTURE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "prophesee-supervisor-fixture-{}-{sequence}.bin",
            std::process::id()
        ));
        fs::write(&path, bytes).expect("write supervisor fixture input");
        path
    }

    fn fixture_launch(
        payload: &[u8],
        stderr: &[u8],
        exit: i32,
        hold_stdin: bool,
        ignore_sigint: bool,
        stall: bool,
        announce: bool,
    ) -> Launch {
        let mut args = Vec::new();
        if !payload.is_empty() {
            args.push("--payload".to_owned());
            args.push(fixture_file(payload).to_string_lossy().into_owned());
        }
        if !stderr.is_empty() {
            args.push("--stderr".to_owned());
            args.push(fixture_file(stderr).to_string_lossy().into_owned());
        }
        if exit != 0 {
            args.push("--exit".to_owned());
            args.push(exit.to_string());
        }
        if hold_stdin {
            args.push("--hold-stdin".to_owned());
        }
        if ignore_sigint {
            args.push("--ignore-sigint".to_owned());
        }
        if stall {
            args.push("--stall".to_owned());
        }
        if announce {
            args.push("--announce".to_owned());
        }
        Launch {
            program: fixture_program(),
            args,
            output: PathBuf::new(),
            telemetry: false,
        }
    }

    fn child_for_bytes(bytes: &[u8], stderr: &str, exit: i32) -> Launch {
        fixture_launch(bytes, stderr.as_bytes(), exit, false, false, false, false)
    }

    #[test]
    fn real_child_error_packets_are_typed_deduplicated_and_not_joined_with_stderr() {
        let cause = "EVK4: device not found; EVK3 HD: device not found";
        let mut bytes = error_message("camera_unavailable", cause);
        bytes.extend(error_message("camera_unavailable", cause));
        bytes.extend(error_message("camera_busy", cause));
        let launch = child_for_bytes(&bytes, "native_worker: duplicated detail\n", 0);
        let supervisor = Supervisor::new();
        let subscription = supervisor.subscribe();
        supervisor
            .start_source(launch, Some(capture_protocol::Source::Camera))
            .unwrap();
        let snapshot = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(8),
            |snapshot| snapshot.phase == Phase::Error && snapshot.session_errors.len() == 2,
            "camera error packet was not retained as one typed diagnostic",
        );
        assert_eq!(
            snapshot.session_errors[0].kind,
            crate::session_diagnostics::DiagnosticKind::CameraUnavailable
        );
        assert_eq!(snapshot.session_errors[0].detail, cause);
        assert_eq!(
            snapshot.session_errors[1].kind,
            crate::session_diagnostics::DiagnosticKind::CameraBusy
        );
        assert!(snapshot.stderr.contains("duplicated detail"));
        assert!(!snapshot.message.contains(cause));
        let primary = SessionDiagnostic::primary(&snapshot.session_errors).unwrap();
        assert_eq!(primary.title(), "No camera connected");
        assert_eq!(primary.copy_text().matches(cause).count(), 1);
    }

    #[test]
    fn reader_state_caps_diagnostic_count_and_deduplicates_category_and_cause() {
        let mut state = ReaderState::default();
        state.push_session_error("camera_unavailable", "same cause");
        state.push_session_error("camera_unavailable", "same cause");
        assert_eq!(state.session_errors.len(), 1);
        state.push_session_error("camera_busy", "same cause");
        assert_eq!(state.session_errors.len(), 2);
        for index in 0..(MAX_SESSION_DIAGNOSTICS + 4) {
            state.push_session_error("camera_read", &format!("read error {index}"));
        }
        assert_eq!(state.session_errors.len(), MAX_SESSION_DIAGNOSTICS);
        assert!(
            state
                .session_errors
                .iter()
                .all(|diagnostic| diagnostic.detail.len()
                    <= crate::session_diagnostics::MAX_DIAGNOSTIC_DETAIL_BYTES)
        );
    }

    #[test]
    fn retry_and_source_restart_clear_the_previous_error_set() {
        let mut bytes = error_message("camera_unavailable", "fixture: no camera");
        let supervisor = Supervisor::new();
        let subscription = supervisor.subscribe();
        let launch = |bytes: &[u8]| child_for_bytes(bytes, "", 0);
        supervisor
            .start_source(launch(&bytes), Some(capture_protocol::Source::Camera))
            .unwrap();
        let first = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(8),
            |snapshot| snapshot.phase == Phase::Error && !snapshot.session_errors.is_empty(),
            "fixture camera error did not reach terminal state",
        );
        assert_eq!(first.session_errors.len(), 1);

        supervisor
            .start_source(
                launch(&finished_message(0)),
                Some(capture_protocol::Source::Camera),
            )
            .unwrap();
        let retry = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(8),
            |snapshot| snapshot.phase == Phase::Completed,
            "camera retry fixture did not complete",
        );
        assert!(retry.session_errors.is_empty());

        bytes = error_message("camera_busy", "fixture: busy");
        supervisor
            .start_source(launch(&bytes), Some(capture_protocol::Source::Camera))
            .unwrap();
        let second = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(8),
            |snapshot| snapshot.phase == Phase::Error && !snapshot.session_errors.is_empty(),
            "second fixture error did not reach terminal state",
        );
        assert_eq!(
            second.session_errors[0].kind,
            crate::session_diagnostics::DiagnosticKind::CameraBusy
        );

        supervisor
            .start_source(
                launch(&finished_message(0)),
                Some(capture_protocol::Source::Synthetic),
            )
            .unwrap();
        let changed_source = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(8),
            |snapshot| snapshot.phase == Phase::Completed,
            "source restart fixture did not complete",
        );
        assert_eq!(
            changed_source.source,
            Some(capture_protocol::Source::Synthetic)
        );
        assert!(changed_source.session_errors.is_empty());
    }

    fn decoded_event_count(path: &std::path::Path) -> u64 {
        let bytes = fs::read(path).expect("read native MCAP for event count");
        let mut total = 0_u64;
        for message in mcap::MessageStream::new(&bytes).expect("open native MCAP messages") {
            let message = message.expect("read native MCAP message");
            if message.channel.topic == "/events" {
                total += u64::from(u32::from_le_bytes(
                    message.data[4..8]
                        .try_into()
                        .expect("native event batch count"),
                ));
            }
        }
        total
    }
    fn replay_recording(path: &Path) -> (u64, u64) {
        use native_recording::NativeRecorder;
        use native_stream_types::{NativeBatch, NativeDeviceInfo, NativeEvent, NativeTrigger};
        let info = NativeDeviceInfo {
            name: "Synthetic replay fixture".into(),
            serial: "fixture-serial".into(),
            width: 32,
            height: 24,
        };
        let batch = NativeBatch {
            events: vec![
                NativeEvent {
                    t_us: 100,
                    x: 1,
                    y: 1,
                    on: true,
                },
                NativeEvent {
                    t_us: 110,
                    x: 2,
                    y: 2,
                    on: false,
                },
                NativeEvent {
                    t_us: 120,
                    x: 3,
                    y: 3,
                    on: true,
                },
                NativeEvent {
                    t_us: 130,
                    x: 4,
                    y: 4,
                    on: true,
                },
            ],
            triggers: vec![
                NativeTrigger {
                    t_us: 130,
                    id: 0,
                    rising: true,
                },
                NativeTrigger {
                    t_us: 130,
                    id: 1,
                    rising: false,
                },
            ],
            sensor_clock_us: 130,
            received_at: Instant::now(),
            health: None,
        };
        let mut recorder =
            NativeRecorder::start(path, &info, None).expect("start native replay fixture");
        recorder
            .submit(Arc::new(batch))
            .expect("submit native replay fixture");
        let receipt = recorder.finish().expect("finalize native replay fixture");
        (receipt.events_written, receipt.triggers_written)
    }
    fn file_sha256(path: &Path) -> String {
        use sha2::{Digest, Sha256};
        let digest: [u8; 32] = Sha256::digest(fs::read(path).expect("read hashed file")).into();
        digest.iter().map(|byte| format!("{byte:02x}")).collect()
    }
    fn directory_entries(path: &Path) -> Vec<std::ffi::OsString> {
        let mut entries = fs::read_dir(path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        entries.sort();
        entries
    }
    #[test]
    fn preview_texture_uses_gpui_bgra_polarity_colors() {
        let (image, _, _) = PreviewFrame::make_image(&[0, 1, 2], 3, 1).expect("valid test image");
        assert_eq!(
            image.as_bytes(0).unwrap(),
            &[0, 0, 0, 255, 255, 205, 0, 255, 0, 184, 255, 255]
        );
        let (invalid, _, _) = PreviewFrame::make_image(&[3], 1, 1).expect("valid test image");
        assert_eq!(invalid.as_bytes(0).unwrap(), &[0, 0, 0, 255]);
        assert!(PreviewFrame::make_image(&[0], 2, 2).is_none());
    }

    #[test]
    fn synthetic_child_publishes_final_count_and_image_without_output_file() {
        let mut encoded = frame_message(1, &[1, 2]);
        encoded.extend(finished_message(2));
        let supervisor = Supervisor::new();
        supervisor.start(child_for_bytes(&encoded, "", 0)).unwrap();
        let done = wait(&supervisor, Phase::Completed);
        assert_eq!(done.total_events, 2);
        assert_eq!(done.output_bytes, 0);
        assert_eq!(done.completion_reason, Some(CompletionReason::NaturalEnd));
        let frame = done
            .frame
            .expect("replay frame must be published before completion");
        assert_eq!((frame.sensor_width, frame.sensor_height), (2, 1));
        assert_eq!((frame.positive_count, frame.negative_count), (1, 1));
    }
    #[test]
    fn native_worker_replays_production_mcap_to_eof() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory =
            std::env::temp_dir().join(format!("gpui replay ü {} {unique}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let input = directory.join("recording with spaces ü.mcap");
        let (expected_events, expected_triggers) = replay_recording(&input);
        assert_eq!((expected_events, expected_triggers), (4, 2));
        let before_hash = file_sha256(&input);
        let before_entries = directory_entries(&directory);
        let supervisor = Supervisor::new();
        let subscription = supervisor.subscribe();
        supervisor
            .start(Launch {
                program: worker(),
                args: vec![
                    "replay".into(),
                    "--input".into(),
                    input.to_string_lossy().into_owned(),
                    "--accumulation-ms".into(),
                    "50".into(),
                ],
                output: PathBuf::new(),
                telemetry: true,
            })
            .unwrap();
        wait_for_initial_configuration(&supervisor, &subscription);
        let eof = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(10),
            |snapshot| snapshot.total_events == expected_events && snapshot.frame.is_some(),
            "native replay did not reach EOF and publish its final frame",
        );
        assert_eq!(eof.phase, Phase::Running);
        assert_eq!(eof.output_bytes, 0);
        let frame = eof
            .frame
            .expect("replay must flush its final rendered frame");
        assert_eq!((frame.sensor_width, frame.sensor_height), (32, 24));
        assert!(frame.positive_count + frame.negative_count > 0);
        supervisor.stop();
        let done = wait(&supervisor, Phase::Completed);
        assert_eq!(done.total_events, expected_events);
        assert_eq!(done.completion_reason, Some(CompletionReason::OperatorStop));
        assert_eq!(file_sha256(&input), before_hash);
        assert_eq!(directory_entries(&directory), before_entries);
        fs::remove_dir_all(directory).unwrap();
    }
    fn replay_analysis_launch(input: &Path) -> Launch {
        Launch {
            program: worker(),
            args: [
                "replay".to_owned(),
                "--input".to_owned(),
                input.to_string_lossy().into_owned(),
                "--accumulation-ms".to_owned(),
                "50".to_owned(),
            ]
            .into(),
            output: PathBuf::new(),
            telemetry: true,
        }
    }

    fn wait_for_replay_result(
        supervisor: &Supervisor,
        subscription: &SnapshotSubscription,
        generation: u64,
        request_id: u64,
        deadline: Instant,
    ) -> ReplayAnalysisResult {
        loop {
            if let Some(result) = supervisor
                .take_replay_analysis_events()
                .into_iter()
                .find_map(|event| match event {
                    ReplayAnalysisEvent::Result(result)
                        if result.generation.0 == generation
                            && result.request_id.0 == request_id =>
                    {
                        Some(*result)
                    }
                    _ => None,
                })
            {
                return result;
            }
            let snapshot = supervisor.snapshot();
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "replay acknowledgement {generation}/{request_id} timed out: {:?}",
                snapshot
            );
            assert!(
                subscription.wait_timeout(remaining),
                "replay acknowledgement {generation}/{request_id} produced no supervisor event: {:?}",
                supervisor.snapshot()
            );
        }
    }

    #[test]
    fn native_worker_replay_analysis_handshakes_dispatches_after_eof_and_reopens() {
        for _ in 0..8 {
            replay_analysis_handshake_and_reopen_cycle();
        }
    }

    fn replay_analysis_handshake_and_reopen_cycle() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "gpui analysis replay ü {} {unique}",
            std::process::id()
        ));
        fs::create_dir(&directory).unwrap();
        let directory = directory.canonicalize().unwrap();
        let input = directory.join("analysis source with spaces ü.mcap");
        let export = directory.join("analysis exported clip.mcap");
        let (expected_events, expected_triggers) = replay_recording(&input);
        assert_eq!((expected_events, expected_triggers), (4, 2));
        let before_hash = file_sha256(&input);
        let supervisor = Supervisor::new();
        let subscription = supervisor.subscribe();
        supervisor
            .start_source(
                replay_analysis_launch(&input),
                Some(capture_protocol::Source::Replay),
            )
            .unwrap();
        let ready_snapshot = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(20),
            |snapshot| snapshot.phase == Phase::Running && snapshot.replay_analysis_ready.is_some(),
            "production replay worker did not provide validated analysis readiness",
        );
        let ready = ready_snapshot
            .replay_analysis_ready
            .expect("validated replay readiness was observed");
        let generation = ready.generation.0;
        assert_ne!(generation, 0);
        assert_eq!(
            ready.snapshot.timeline.source_path,
            input.canonicalize().unwrap()
        );
        let eof_snapshot = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(20),
            |snapshot| snapshot.phase == Phase::Running && snapshot.total_events == expected_events,
            "replay did not consume its MCAP through EOF while retaining the analysis session",
        );
        assert_eq!(eof_snapshot.phase, Phase::Running);
        assert!(eof_snapshot.replay_analysis_ready.is_some());

        let stale_request = ReplayAnalysisRequest {
            generation: crate::replay_analysis_ui::ReplaySessionGeneration(generation + 1),
            request_id: crate::replay_analysis_ui::ReplayRequestId(1),
            input_path: input.clone(),
            operation: ReplayOperation::SetPlayback { playing: false },
        };
        assert!(
            supervisor
                .submit_replay_analysis_request(stale_request)
                .unwrap_err()
                .contains("stale")
        );

        supervisor
            .submit_replay_analysis_request(ReplayAnalysisRequest {
                generation: ready.generation,
                request_id: crate::replay_analysis_ui::ReplayRequestId(1),
                input_path: input.clone(),
                operation: ReplayOperation::SetPlayback { playing: false },
            })
            .unwrap_or_else(|error| {
                panic!(
                    "replay pause admission failed: {error}; snapshot={:?}",
                    supervisor.snapshot()
                )
            });
        let paused = wait_for_replay_result(
            &supervisor,
            &subscription,
            generation,
            1,
            Instant::now() + Duration::from_secs(20),
        );
        let crate::replay_analysis_ui::ReplayAnalysisOutcome::Applied {
            snapshot: paused_snapshot,
            ..
        } = paused.outcome
        else {
            panic!("playback pause was not acknowledged by the replay worker: {paused:?}");
        };
        assert!(!paused_snapshot.timeline.playing);

        supervisor
            .submit_replay_analysis_request(ReplayAnalysisRequest {
                generation: ready.generation,
                request_id: crate::replay_analysis_ui::ReplayRequestId(2),
                input_path: input.clone(),
                operation: ReplayOperation::Seek {
                    sensor_time_us: 110,
                    reset_temporal_state: true,
                },
            })
            .unwrap();
        let sought = wait_for_replay_result(
            &supervisor,
            &subscription,
            generation,
            2,
            Instant::now() + Duration::from_secs(20),
        );
        let crate::replay_analysis_ui::ReplayAnalysisOutcome::Applied {
            snapshot: sought_snapshot,
            temporal_state_reset,
        } = sought.outcome
        else {
            panic!("seek was not acknowledged by the replay worker: {sought:?}");
        };
        assert_eq!(sought_snapshot.timeline.cursor_us, 110);
        assert!(temporal_state_reset);

        let filters = crate::replay_analysis_ui::ReplayFilterChain {
            filters: vec![crate::replay_analysis_ui::ReplayFilterSpec::Polarity(
                crate::replay_analysis_ui::PolarityFilter {
                    include_on: true,
                    include_off: false,
                },
            )],
        };
        supervisor
            .submit_replay_analysis_request(ReplayAnalysisRequest {
                generation: ready.generation,
                request_id: crate::replay_analysis_ui::ReplayRequestId(3),
                input_path: input.clone(),
                operation: ReplayOperation::SetFilters {
                    filters: filters.clone(),
                    preserve_original_events: true,
                    reset_temporal_state: true,
                },
            })
            .unwrap();
        let filtered = wait_for_replay_result(
            &supervisor,
            &subscription,
            generation,
            3,
            Instant::now() + Duration::from_secs(20),
        );
        let crate::replay_analysis_ui::ReplayAnalysisOutcome::Applied {
            snapshot: filtered_snapshot,
            ..
        } = filtered.outcome
        else {
            panic!("filter update was not acknowledged by the replay worker: {filtered:?}");
        };
        assert_eq!(filtered_snapshot.filters, filters);

        let range = crate::replay_analysis_ui::SensorTimeRange::new(100, 131).unwrap();
        supervisor
            .submit_replay_analysis_request(ReplayAnalysisRequest {
                generation: ready.generation,
                request_id: crate::replay_analysis_ui::ReplayRequestId(4),
                input_path: input.clone(),
                operation: ReplayOperation::ExportClip {
                    range,
                    mode: crate::replay_analysis_ui::ClipExportMode::OriginalEvents,
                    filter_specs: crate::replay_analysis_ui::ReplayFilterChain::empty(),
                    output_path: export.clone(),
                    source_generation: ready.generation,
                },
            })
            .unwrap();
        let exported = wait_for_replay_result(
            &supervisor,
            &subscription,
            generation,
            4,
            Instant::now() + Duration::from_secs(20),
        );
        let crate::replay_analysis_ui::ReplayAnalysisOutcome::Exported(receipt) = exported.outcome
        else {
            panic!("clip export was not acknowledged by the replay worker: {exported:?}");
        };
        assert_eq!(receipt.events_written, expected_events);
        assert_eq!(receipt.triggers_written, expected_triggers);
        assert_eq!(receipt.output_path, export);
        assert_eq!(decoded_event_count(&receipt.output_path), expected_events);
        assert_eq!(file_sha256(&input), before_hash);

        supervisor.stop();
        let stopped = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(10),
            |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
            "replay analysis stop did not drain pipes and reap its worker",
        );
        assert_eq!(stopped.phase, Phase::Completed, "{}", stopped.message);

        assert!(stopped.replay_analysis_ready.is_none());
        assert!(
            supervisor
                .submit_replay_analysis_request(ReplayAnalysisRequest {
                    generation: ready.generation,
                    request_id: crate::replay_analysis_ui::ReplayRequestId(5),
                    input_path: input.clone(),
                    operation: ReplayOperation::SetPlayback { playing: true },
                })
                .unwrap_err()
                .contains("active replay")
        );

        supervisor
            .start_source(
                replay_analysis_launch(&input),
                Some(capture_protocol::Source::Replay),
            )
            .unwrap();
        let reopened_snapshot = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(20),
            |snapshot| snapshot.phase == Phase::Running && snapshot.replay_analysis_ready.is_some(),
            "reopened replay did not establish a new analysis readiness handshake",
        );
        let reopened = reopened_snapshot
            .replay_analysis_ready
            .expect("reopened replay readiness was observed");
        assert_ne!(reopened.generation, ready.generation);
        assert_eq!(
            reopened.snapshot.timeline.source_path,
            input.canonicalize().unwrap()
        );
        assert!(
            supervisor
                .submit_replay_analysis_request(ReplayAnalysisRequest {
                    generation: ready.generation,
                    request_id: crate::replay_analysis_ui::ReplayRequestId(1),
                    input_path: input.clone(),
                    operation: ReplayOperation::Seek {
                        sensor_time_us: 120,
                        reset_temporal_state: true,
                    },
                })
                .unwrap_err()
                .contains("stale")
        );
        supervisor
            .submit_replay_analysis_request(ReplayAnalysisRequest {
                generation: reopened.generation,
                request_id: crate::replay_analysis_ui::ReplayRequestId(1),
                input_path: input.clone(),
                operation: ReplayOperation::Seek {
                    sensor_time_us: 120,
                    reset_temporal_state: true,
                },
            })
            .unwrap();
        let reopened_seek = wait_for_replay_result(
            &supervisor,
            &subscription,
            reopened.generation.0,
            1,
            Instant::now() + Duration::from_secs(20),
        );
        assert!(matches!(
            reopened_seek.outcome,
            crate::replay_analysis_ui::ReplayAnalysisOutcome::Applied { .. }
        ));
        supervisor.stop();
        let reopened_stopped = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(10),
            |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
            "reopened replay did not cleanly stop",
        );
        assert_eq!(
            reopened_stopped.phase,
            Phase::Completed,
            "{}; worker diagnostics: {}",
            reopened_stopped.message,
            reopened_stopped.stderr
        );
        assert!(reopened_stopped.replay_analysis_ready.is_none());
        assert_eq!(file_sha256(&input), before_hash);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn replay_analysis_relocates_after_rename_and_accepts_playback() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "gpui rename replay ü {} {unique}",
            std::process::id()
        ));
        fs::create_dir(&directory).unwrap();
        let directory = directory.canonicalize().unwrap();
        let input = directory.join("rename source.mcap");
        let renamed = directory.join("rename target.mcap");
        let _ = replay_recording(&input);
        let supervisor = Supervisor::new();
        let subscription = supervisor.subscribe();
        supervisor
            .start_source(
                replay_analysis_launch(&input),
                Some(capture_protocol::Source::Replay),
            )
            .unwrap();
        let ready_snapshot = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(20),
            |snapshot| snapshot.phase == Phase::Running && snapshot.replay_analysis_ready.is_some(),
            "replay worker did not provide validated analysis readiness",
        );
        let ready = ready_snapshot
            .replay_analysis_ready
            .expect("validated replay readiness was observed");
        fs::rename(&input, &renamed).unwrap();
        supervisor
            .submit_replay_analysis_request(ReplayAnalysisRequest {
                generation: ready.generation,
                request_id: crate::replay_analysis_ui::ReplayRequestId(1),
                input_path: renamed.clone(),
                operation: ReplayOperation::RelocateSource {
                    path: renamed.clone(),
                },
            })
            .unwrap();
        let relocated = wait_for_replay_result(
            &supervisor,
            &subscription,
            ready.generation.0,
            1,
            Instant::now() + Duration::from_secs(20),
        );
        let crate::replay_analysis_ui::ReplayAnalysisOutcome::Applied {
            snapshot: relocated_snapshot,
            ..
        } = relocated.outcome
        else {
            panic!("source relocation was not acknowledged: {relocated:?}");
        };
        let renamed = renamed.canonicalize().unwrap();
        assert_eq!(relocated_snapshot.timeline.source_path, renamed);
        let updated_snapshot = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(5),
            |snapshot| {
                snapshot
                    .replay_analysis_ready
                    .as_ref()
                    .is_some_and(|ready| ready.snapshot.timeline.source_path == renamed)
            },
            "supervisor did not refresh the relocated replay source path",
        );
        let updated = updated_snapshot
            .replay_analysis_ready
            .expect("relocation must refresh the supervisor readiness snapshot");
        assert_eq!(updated.snapshot.timeline.source_path, renamed);

        supervisor
            .submit_replay_analysis_request(ReplayAnalysisRequest {
                generation: ready.generation,
                request_id: crate::replay_analysis_ui::ReplayRequestId(2),
                input_path: renamed.clone(),
                operation: ReplayOperation::SetPlayback { playing: true },
            })
            .unwrap();
        let played = wait_for_replay_result(
            &supervisor,
            &subscription,
            ready.generation.0,
            2,
            Instant::now() + Duration::from_secs(20),
        );
        let crate::replay_analysis_ui::ReplayAnalysisOutcome::Applied {
            snapshot: played_snapshot,
            ..
        } = played.outcome
        else {
            panic!("playback after rename was not acknowledged: {played:?}");
        };
        assert!(played_snapshot.timeline.playing);
        supervisor.stop();
        let stopped = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(10),
            |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
            "renamed replay did not cleanly stop",
        );
        assert_eq!(stopped.phase, Phase::Completed, "{}", stopped.message);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn replay_analysis_loops_full_recording_and_selected_range_without_stalling() {
        use native_recording::NativeRecorder;
        use native_stream_types::{NativeBatch, NativeDeviceInfo, NativeEvent};

        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory =
            std::env::temp_dir().join(format!("gpui loop replay {} {unique}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let directory = directory.canonicalize().unwrap();
        let input = directory.join("loop source.mcap");
        let info = NativeDeviceInfo {
            name: "Synthetic loop fixture".into(),
            serial: "loop-serial".into(),
            width: 32,
            height: 24,
        };
        let mut recorder =
            NativeRecorder::start(&input, &info, None).expect("start loop replay fixture");
        let base_us = 1_000_000_u64;
        for step in 0..40_u64 {
            let t0 = base_us + step * 10_000;
            let events = (0..5_u64)
                .map(|offset| NativeEvent {
                    t_us: t0 + offset * 2_000,
                    x: ((step + offset) % 32) as u16,
                    y: (step % 24) as u16,
                    on: (step + offset) % 2 == 0,
                })
                .collect::<Vec<_>>();
            recorder
                .submit(Arc::new(NativeBatch {
                    sensor_clock_us: t0 + 8_000,
                    events,
                    triggers: Vec::new(),
                    received_at: Instant::now(),
                    health: None,
                }))
                .expect("write loop batch");
        }
        recorder.finish().expect("finish loop replay fixture");

        let supervisor = Supervisor::new();
        let subscription = supervisor.subscribe();
        let mut launch = replay_analysis_launch(&input);
        launch.args.extend(["--preview-fps".into(), "60".into()]);
        supervisor
            .start_source(launch, Some(capture_protocol::Source::Replay))
            .unwrap();
        let ready_snapshot = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(20),
            |snapshot| snapshot.phase == Phase::Running && snapshot.replay_analysis_ready.is_some(),
            "loop replay worker did not become ready",
        );
        let ready = ready_snapshot
            .replay_analysis_ready
            .expect("validated loop replay readiness");
        let canonical = input.canonicalize().unwrap();
        assert!(!ready.snapshot.timeline.playback_loop);

        let _ = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(10),
            |snapshot| {
                snapshot
                    .frame
                    .as_ref()
                    .is_some_and(|frame| frame.sensor_clock_us >= base_us + 398_000)
            },
            "initial non-looping replay did not reach the end of the recording",
        );
        std::thread::sleep(Duration::from_millis(50));

        supervisor
            .submit_replay_analysis_request(ReplayAnalysisRequest {
                generation: ready.generation,
                request_id: crate::replay_analysis_ui::ReplayRequestId(1),
                input_path: canonical.clone(),
                operation: ReplayOperation::SetPlaybackLoop { enabled: true },
            })
            .unwrap();
        let looped = wait_for_replay_result(
            &supervisor,
            &subscription,
            ready.generation.0,
            1,
            Instant::now() + Duration::from_secs(10),
        );
        let crate::replay_analysis_ui::ReplayAnalysisOutcome::Applied {
            snapshot: looped_snapshot,
            ..
        } = looped.outcome
        else {
            panic!("enabling playback loop was not acknowledged: {looped:?}");
        };
        assert!(looped_snapshot.timeline.playback_loop);
        assert_eq!(looped_snapshot.timeline.cursor_us, base_us);

        let mut full_wraps = 0_usize;
        let mut full_last_seq = supervisor
            .snapshot()
            .frame
            .as_ref()
            .map_or(0, |frame| frame.sequence);
        let mut full_last_clock = 0_u64;
        let full_deadline = Instant::now() + Duration::from_secs(10);
        while full_wraps < 1 && Instant::now() < full_deadline {
            let current = supervisor.snapshot();
            if let Some(frame) = current.frame.as_ref()
                && frame.sequence > full_last_seq
            {
                full_last_seq = frame.sequence;
                if full_last_clock >= base_us + 250_000
                    && frame.sensor_clock_us <= base_us + 150_000
                {
                    full_wraps += 1;
                }
                full_last_clock = frame.sensor_clock_us;
            }
            let _ = subscription.wait_timeout(Duration::from_millis(20));
        }
        assert!(
            full_wraps >= 1,
            "expected full-recording loop to wrap across EOF without stalling (last_clock={full_last_clock})"
        );

        let range_start = base_us + 100_000;
        let range_end_exclusive = base_us + 200_000;
        supervisor
            .submit_replay_analysis_request(ReplayAnalysisRequest {
                generation: ready.generation,
                request_id: crate::replay_analysis_ui::ReplayRequestId(2),
                input_path: canonical.clone(),
                operation: ReplayOperation::SelectRange {
                    range: crate::replay_analysis_ui::SensorTimeRange::new(
                        range_start,
                        u128::from(range_end_exclusive),
                    )
                    .unwrap(),
                },
            })
            .unwrap();
        let ranged = wait_for_replay_result(
            &supervisor,
            &subscription,
            ready.generation.0,
            2,
            Instant::now() + Duration::from_secs(10),
        );
        let crate::replay_analysis_ui::ReplayAnalysisOutcome::Applied {
            snapshot: ranged_snapshot,
            ..
        } = ranged.outcome
        else {
            panic!("range selection was not acknowledged: {ranged:?}");
        };
        assert!(ranged_snapshot.timeline.playback_loop);
        assert_eq!(ranged_snapshot.timeline.cursor_us, range_start);

        let mut wraps = 0_usize;
        let mut last_sequence = supervisor
            .snapshot()
            .frame
            .as_ref()
            .map_or(0, |frame| frame.sequence);
        let mut last_clock = 0_u64;
        let deadline = Instant::now() + Duration::from_secs(10);
        while wraps < 2 && Instant::now() < deadline {
            let current = supervisor.snapshot();
            if let Some(frame) = current.frame.as_ref()
                && frame.sequence > last_sequence
            {
                last_sequence = frame.sequence;
                if frame.sensor_clock_us >= range_start
                    && frame.sensor_clock_us < range_end_exclusive
                {
                    if last_clock > 0 && frame.sensor_clock_us + 20_000 < last_clock {
                        wraps += 1;
                    }
                    last_clock = frame.sensor_clock_us;
                }
            }
            let _ = subscription.wait_timeout(Duration::from_millis(20));
        }
        assert!(
            wraps >= 2,
            "expected at least 2 loop wraps inside [{range_start}, {range_end_exclusive}), observed {wraps} (last_clock={last_clock})"
        );

        supervisor
            .submit_replay_analysis_request(ReplayAnalysisRequest {
                generation: ready.generation,
                request_id: crate::replay_analysis_ui::ReplayRequestId(3),
                input_path: canonical.clone(),
                operation: ReplayOperation::SetPlaybackLoop { enabled: false },
            })
            .unwrap();
        let unlooped = wait_for_replay_result(
            &supervisor,
            &subscription,
            ready.generation.0,
            3,
            Instant::now() + Duration::from_secs(10),
        );
        let crate::replay_analysis_ui::ReplayAnalysisOutcome::Applied {
            snapshot: unlooped_snapshot,
            ..
        } = unlooped.outcome
        else {
            panic!("disabling playback loop was not acknowledged: {unlooped:?}");
        };
        assert!(!unlooped_snapshot.timeline.playback_loop);

        let _ = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(10),
            |snapshot| {
                snapshot
                    .frame
                    .as_ref()
                    .is_some_and(|frame| frame.sensor_clock_us >= base_us + 350_000)
            },
            "disabling loop did not allow playback to continue past the old out point",
        );

        supervisor.stop();
        let stopped = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(10),
            |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
            "loop replay did not cleanly stop",
        );
        assert_eq!(stopped.phase, Phase::Completed, "{}", stopped.message);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn malformed_analysis_replay_fails_without_ready_and_drains_pipes() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "gpui malformed replay ü {} {unique}",
            std::process::id()
        ));
        fs::create_dir(&directory).unwrap();
        let input = directory.join("malformed replay.mcap");
        fs::write(&input, b"not an MCAP recording").unwrap();
        let supervisor = Supervisor::new();
        let subscription = supervisor.subscribe();
        supervisor
            .start_source(
                replay_analysis_launch(&input),
                Some(capture_protocol::Source::Replay),
            )
            .unwrap();
        let failed = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(20),
            |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
            "malformed MCAP replay did not report a terminal worker result",
        );
        assert_eq!(failed.phase, Phase::Error, "{}", failed.message);
        assert!(failed.replay_analysis_ready.is_none());
        let diagnostic = failed
            .session_errors
            .iter()
            .find(|diagnostic| diagnostic.category == "acquisition")
            .expect("malformed replay must retain its structured acquisition error");
        assert!(!diagnostic.detail.is_empty());
        assert!(!failed.stderr.contains("acquisition:"));
        assert_eq!(failed.output_bytes, 0);
        assert_eq!(fs::read(&input).unwrap(), b"not an MCAP recording");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn spawn_failure_surfaces() {
        let s = Supervisor::new();
        s.start(Launch {
            program: PathBuf::from("/no/such/program"),
            args: vec![],
            output: PathBuf::new(),
            telemetry: false,
        })
        .unwrap();
        let result = wait(&s, Phase::Error);
        assert!(result.message.contains("Could not start"));
    }
    #[test]
    fn worker_error_and_stderr_are_surfaced() {
        let encoded = error_message("recording", "fixture injected writer failure");
        let launch = child_for_bytes(&encoded, "fixture child stderr\n", 7);
        let s = Supervisor::new();
        s.start(launch).unwrap();
        let result = wait(&s, Phase::Error);
        assert!(result.message.contains("exit status: 7"));
        assert_eq!(result.session_errors.len(), 1);
        let diagnostic = &result.session_errors[0];
        assert_eq!(diagnostic.category, "recording");
        assert_eq!(diagnostic.detail, "fixture injected writer failure");
        assert_eq!(
            diagnostic.severity(),
            crate::session_diagnostics::DiagnosticSeverity::DataIntegrity
        );
        assert!(!result.stderr.contains("fixture injected writer failure"));
        assert!(result.stderr.contains("fixture child stderr"));
    }

    #[test]
    fn multibyte_and_invalid_stderr_are_drained_through_the_final_diagnostic() {
        let supervisor = Supervisor::new();
        let mut stderr = "🧪".repeat(400).into_bytes();
        stderr.extend_from_slice(b"\xff\nfinal-diagnostic-sentinel\n");
        supervisor
            .start(fixture_launch(&[], &stderr, 1, false, false, false, false))
            .unwrap();
        let snapshot = wait(&supervisor, Phase::Error);
        assert!(
            snapshot.stderr.contains("final-diagnostic-sentinel"),
            "{}",
            snapshot.stderr
        );
        assert!(snapshot.stderr.len() <= STDERR_LIMIT);
    }

    #[test]
    fn stalled_control_reader_cannot_defeat_stop_deadline_or_reaping() {
        let supervisor = Supervisor::new();
        let subscription = supervisor.subscribe();
        supervisor
            .start(fixture_launch(&[], b"", 0, false, true, true, true))
            .unwrap();
        let started = Instant::now();
        let deadline = started + Duration::from_secs(8);
        let ready = wait_for_event(
            &supervisor,
            &subscription,
            deadline,
            |snapshot| snapshot.stderr.contains("fixture pid="),
            "stalled control fixture did not start",
        );
        let pid: i32 = ready
            .stderr
            .lines()
            .find_map(|line| line.strip_prefix("fixture pid="))
            .unwrap()
            .parse()
            .unwrap();
        supervisor
            .control
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .try_send(Control::Configuration(
                vec![0; capture_protocol::MAX_ENVELOPE_BYTES],
                1,
                2,
            ))
            .unwrap();
        supervisor.signal_worker(WakeReason::Control);
        supervisor.stop();
        let terminal = wait_for_event(
            &supervisor,
            &subscription,
            deadline,
            |snapshot| {
                !matches!(
                    snapshot.phase,
                    Phase::Starting | Phase::Running | Phase::Stopping
                )
            },
            "stalled control fixture survived the stop deadline",
        );
        assert!(started.elapsed() < Duration::from_secs(8));
        assert_eq!(terminal.phase, Phase::Error);
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
    }
    #[test]
    fn duplicate_start_is_rejected() {
        let output =
            std::env::temp_dir().join(format!("gpui-duplicate-{}.mcap", std::process::id()));
        let s = Supervisor::new();
        s.start(launch(
            &[worker().to_str().unwrap(), "synthetic"],
            output.clone(),
        ))
        .unwrap();
        wait_frame(&s);
        assert!(s.start(launch(&[], PathBuf::new())).is_err());
        s.stop();
        let _ = wait(&s, Phase::Completed);
    }
    #[test]
    fn preview_is_bounded_under_overflow() {
        let mut encoded = Vec::new();
        for sequence in 1..=1024 {
            encoded.extend(frame_message(sequence, &[1, 2]));
        }
        encoded.extend(finished_message(0));
        let s = Supervisor::new();
        s.start(child_for_bytes(&encoded, "", 0)).unwrap();
        let done = wait(&s, Phase::Completed);
        let frame = done
            .frame
            .expect("latest frame must survive bounded preview overflow");
        assert_eq!(frame.sequence, 1024);
        assert_eq!((frame.positive_count, frame.negative_count), (1, 1));
        assert_eq!(done.output_bytes, 0);
    }
    #[test]
    fn completion_on_unexpected_exit_preserves_status_and_stderr() {
        let s = Supervisor::new();
        s.start(fixture_launch(
            &[],
            b"fixture stream disconnected\n",
            7,
            false,
            false,
            false,
            false,
        ))
        .unwrap();
        let result = wait(&s, Phase::Error);
        assert!(result.message.contains("exit status: 7"));
        assert!(result.stderr.contains("fixture stream disconnected"));
    }

    #[test]
    fn successful_exit_without_session_finished_is_error_and_fails_unconfirmed_recording() {
        let bytes = diagnostics_message(
            capture_protocol::wire::RecordingPhase::Recording,
            "/scratch/abandoned.mcap",
        );
        let supervisor = Supervisor::new();
        supervisor.start(child_for_bytes(&bytes, "", 0)).unwrap();
        let snapshot = wait(&supervisor, Phase::Error);
        assert!(
            snapshot.message.contains("completion acknowledgement"),
            "{}",
            snapshot.message
        );
        let recording = snapshot
            .diagnostics
            .as_ref()
            .expect("recording diagnostics")
            .recording
            .clone();
        assert_eq!(
            recording.phase,
            Some(capture_protocol::wire::RecordingPhase::Failed)
        );
        assert_eq!(
            recording.outcome,
            capture_protocol::wire::RecordingOutcome::AbortedIncomplete
        );
        assert!(!recording.finalized);
        assert!(
            recording
                .error
                .as_deref()
                .is_some_and(|error| error.contains("incomplete or unconfirmed")),
            "{recording:?}"
        );
    }

    #[test]
    fn stop_timeout_with_active_recording_fails_unconfirmed_recording() {
        let bytes = diagnostics_message(
            capture_protocol::wire::RecordingPhase::Recording,
            "/scratch/stop-timeout.mcap",
        );
        let supervisor = Supervisor::new();
        let subscription = supervisor.subscribe();
        supervisor
            .start_source(
                fixture_launch(&bytes, b"", 0, false, true, true, false),
                Some(capture_protocol::Source::Synthetic),
            )
            .unwrap();
        wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(5),
            |snapshot| {
                snapshot.diagnostics.as_ref().is_some_and(|diagnostics| {
                    diagnostics.recording.phase
                        == Some(capture_protocol::wire::RecordingPhase::Recording)
                })
            },
            "fixture did not publish its active recording diagnostics",
        );
        supervisor.stop();
        let snapshot = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(10),
            |snapshot| snapshot.phase == Phase::Error,
            "forced stop did not reach a terminal error",
        );
        assert!(
            snapshot.message.contains("Stop timed out"),
            "{}",
            snapshot.message
        );
        let recording = snapshot
            .diagnostics
            .as_ref()
            .expect("recording diagnostics")
            .recording
            .clone();
        assert_eq!(
            recording.phase,
            Some(capture_protocol::wire::RecordingPhase::Failed)
        );
        assert_eq!(
            recording.outcome,
            capture_protocol::wire::RecordingOutcome::AbortedIncomplete
        );
        assert!(!recording.finalized);
        assert!(
            recording
                .error
                .as_deref()
                .is_some_and(|error| error.contains("incomplete or unconfirmed")),
            "{recording:?}"
        );
    }
    #[test]
    fn recording_start_and_stop_are_independent_of_preview_and_session() {
        let dir =
            std::env::temp_dir().join(format!("gpui-independent-record-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let out = dir.join("independent.mcap");
        let s = Supervisor::new();
        let subscription = s.subscribe();
        s.start_source(
            launch(&[worker().to_str().unwrap(), "synthetic"], PathBuf::new()),
            Some(capture_protocol::Source::Synthetic),
        )
        .unwrap();
        wait_frame(&s);
        s.command(
            UiCommand::StartRecording,
            out.to_string_lossy().into_owned(),
            50,
        )
        .unwrap();
        wait_for_event(
            &s,
            &subscription,
            Instant::now() + Duration::from_secs(8),
            |snapshot| {
                snapshot.diagnostics.as_ref().is_some_and(|diagnostics| {
                    diagnostics.recording.phase
                        == Some(capture_protocol::wire::RecordingPhase::Recording)
                })
            },
            "recording did not acknowledge start",
        );
        advance_synthetic_until_recorded(&s, &subscription);
        s.command(UiCommand::StopRecording, String::new(), 50)
            .unwrap();
        let finalized = wait_for_event(
            &s,
            &subscription,
            Instant::now() + Duration::from_secs(5),
            |snapshot| {
                snapshot
                    .diagnostics
                    .as_ref()
                    .is_some_and(|diagnostics| diagnostics.recording.finalized)
            },
            "recording did not finalize",
        );
        assert_eq!(finalized.phase, Phase::Running);
        assert!(finalized.frame.is_some());
        let recording = finalized.diagnostics.unwrap().recording;
        assert!(recording.events_written.unwrap() > 0);
        assert_eq!(decoded_event_count(&out), recording.events_written.unwrap());
        assert_eq!(
            fs::metadata(&out).unwrap().len(),
            recording.bytes_written.unwrap()
        );
        assert!(recording.finalized);
        s.stop();
        assert_eq!(wait(&s, Phase::Completed).phase, Phase::Completed);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn recording_failure_keeps_preview_running_until_source_exit() {
        let dir = std::env::temp_dir().join(format!("gpui-record-failure-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let recording_directory = dir.join("active");
        let relocated_directory = dir.join("relocated");
        let output = recording_directory.join("failed.mcap");
        fs::create_dir_all(&recording_directory).unwrap();
        let supervisor = Supervisor::new();
        let subscription = supervisor.subscribe();
        supervisor
            .start_source(
                launch(&[worker().to_str().unwrap(), "synthetic"], PathBuf::new()),
                Some(capture_protocol::Source::Synthetic),
            )
            .unwrap();
        wait_for_synthetic_ready(&supervisor, &subscription);
        wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(5),
            |snapshot| snapshot.phase == Phase::Running && snapshot.frame.is_some(),
            "synthetic source did not publish its initial frame",
        );
        supervisor
            .command(
                UiCommand::StartRecording,
                output.to_string_lossy().into_owned(),
                50,
            )
            .unwrap();
        wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(5),
            |snapshot| {
                snapshot.diagnostics.as_ref().is_some_and(|diagnostics| {
                    diagnostics.recording.phase
                        == Some(capture_protocol::wire::RecordingPhase::Recording)
                })
            },
            "worker did not acknowledge recording start",
        );
        let recording_started = advance_synthetic_until_recorded(&supervisor, &subscription);
        assert!(recording_started.events_written.unwrap_or(0) > 0);
        fs::rename(&recording_directory, &relocated_directory).unwrap();
        std::os::unix::fs::symlink(dir.join("missing"), &recording_directory).unwrap();
        let relocated_output = relocated_directory.join("failed.mcap");
        assert!(relocated_output.is_file());
        supervisor
            .command(UiCommand::StopRecording, String::new(), 50)
            .unwrap();
        let failed_snapshot = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(5),
            |snapshot| {
                snapshot.diagnostics.as_ref().is_some_and(|diagnostics| {
                    let recording = &diagnostics.recording;
                    recording.phase == Some(capture_protocol::wire::RecordingPhase::Failed)
                        && !recording.finalized
                        && recording.events_written.unwrap_or(0) > 0
                        && recording
                            .error
                            .as_deref()
                            .is_some_and(|error| error.contains("No such file or directory"))
                })
            },
            "worker did not report the real directory-finalization failure",
        );
        let failed = failed_snapshot
            .diagnostics
            .as_ref()
            .unwrap()
            .recording
            .clone();
        let failure_frame_sequence = failed_snapshot
            .frame
            .as_ref()
            .map(|frame| frame.sequence)
            .unwrap_or(0);
        supervisor
            .command(UiCommand::ResumePreview, String::new(), 50)
            .unwrap();
        let preview_progress = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(5),
            |snapshot| {
                snapshot
                    .frame
                    .as_ref()
                    .is_some_and(|frame| frame.sequence > failure_frame_sequence)
            },
            "preview did not advance on a post-failure source batch",
        );
        supervisor.stop();
        let terminal = wait_for_event(
            &supervisor,
            &subscription,
            Instant::now() + Duration::from_secs(7),
            |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
            "worker did not exit after source shutdown",
        );
        assert_eq!(terminal.phase, Phase::Error);
        let diagnostic = terminal
            .session_errors
            .iter()
            .find(|diagnostic| diagnostic.category == "recording")
            .expect("recording failure must survive preview updates and shutdown");
        assert_eq!(
            diagnostic.severity(),
            crate::session_diagnostics::DiagnosticSeverity::DataIntegrity
        );
        assert!(
            diagnostic.detail.contains("No such file or directory"),
            "{}",
            diagnostic.detail
        );
        assert!(preview_progress.frame.is_some());
        assert!(
            decoded_event_count(&relocated_output) >= failed.events_written.unwrap(),
            "failed recording contains fewer decoded events than its published count"
        );
        assert!(
            fs::metadata(&relocated_output).unwrap().len() >= failed.bytes_written.unwrap(),
            "failed recording is smaller than its last published byte count"
        );
        assert!(failed.triggers_written.is_some());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn synthetic_rate_is_published() {
        let s = Supervisor::new();
        let subscription = s.subscribe();
        s.start(launch(&["synthetic"], PathBuf::new())).unwrap();
        wait_for_synthetic_ready(&s, &subscription);
        let current = wait_for_event(
            &s,
            &subscription,
            Instant::now() + Duration::from_secs(5),
            |snapshot| {
                snapshot.total_events > 0 && snapshot.event_rate.is_some_and(|rate| rate > 0.0)
            },
            "no positive rate was published after genuine synthetic events",
        );
        assert!(current.total_events > 0);
        assert!(current.event_rate.is_some_and(|rate| rate > 0.0));
        s.stop();
        wait_for_event(
            &s,
            &subscription,
            Instant::now() + Duration::from_secs(7),
            |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
            "synthetic rate worker did not terminate",
        );
    }
    #[test]
    fn forced_timeout_kills_and_reaps() {
        let dir = std::env::temp_dir().join(format!("gpui-timeout-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let out = dir.join("timeout.mcap");
        let encoded = frame_message(1, &[1, 2]);
        let s = Supervisor::new();
        let subscription = s.subscribe();
        let mut launch = fixture_launch(&encoded, b"", 0, true, true, false, true);
        launch.output = out;
        s.start(launch).unwrap();
        let ready = wait_for_event(
            &s,
            &subscription,
            Instant::now() + Duration::from_secs(5),
            |snapshot| snapshot.frame.is_some() && snapshot.stderr.contains("fixture pid="),
            "live pipe fixture did not acknowledge readiness",
        );
        let pid = ready
            .stderr
            .lines()
            .find_map(|line| line.strip_prefix("fixture pid="))
            .expect("fixture PID was drained from stderr")
            .to_owned();
        let alive = Command::new("/bin/kill")
            .args(["-0", &pid])
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(alive.success(), "pipe fixture {pid} exited before Stop");
        s.stop();
        let terminal = wait_for_event(
            &s,
            &subscription,
            Instant::now() + Duration::from_secs(7),
            |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
            "supervisor did not finish the forced-stop path",
        );
        assert_eq!(terminal.phase, Phase::Error);
        assert!(
            terminal.message.contains("child processes were killed"),
            "{}",
            terminal.message
        );
        let alive = Command::new("/bin/kill")
            .args(["-0", &pid])
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(
            !alive.success(),
            "timed-out fixture PID {pid} is still alive"
        );
    }

    #[test]
    fn malformed_and_truncated_binary_messages_are_protocol_errors() {
        let valid = frame_message(1, &[1, 2]);
        let mut malformed = valid.clone();
        malformed[8..12].copy_from_slice(b"NOPE");
        let mut truncated = valid;
        truncated.pop();
        for (name, encoded) in [("bad-identifier", malformed), ("short-payload", truncated)] {
            let s = Supervisor::new();
            s.start(child_for_bytes(&encoded, "", 0)).unwrap();
            let result = wait(&s, Phase::Error);
            assert!(
                result.message.contains("stdout protocol error"),
                "{name}: {}",
                result.message
            );
        }
    }
}

#[cfg(test)]
mod camera_configuration_supervisor_tests {
    use super::*;
    use capture_protocol::{
        configuration::{self, ConfigurationState, DeviceSensorConfiguration, RecordingState},
        wire::{ApplyStatus, ReadbackMode, RecordingPhase, ValueOrigin},
    };

    fn initial_state(generation: u64, phase: RecordingPhase) -> ConfigurationState {
        ConfigurationState {
            session_generation: generation,
            request_id: 1,
            requested: DeviceSensorConfiguration::default(),
            current: None,
            current_origin: ValueOrigin::Unknown,
            applied: None,
            applied_origin: ValueOrigin::Unknown,
            apply_status: ApplyStatus::NotRequested,
            readback_mode: ReadbackMode::Unavailable,
            acknowledged_request_id: 0,
            transport: configuration::TransportOptions::default(),
            visualization: configuration::VisualizationSettings::default(),
            recording: RecordingState {
                phase,
                output_path: None,
                session_generation: generation,
                sensor_configuration_policy:
                    capture_protocol::wire::SensorConfigurationPolicy::FreezeDuringRecording,
            },
            error: None,
        }
    }

    fn diagnostics_with_recording_phase(phase: Option<RecordingPhase>) -> Diagnostics {
        Diagnostics {
            acquisition: capture_protocol::AcquisitionDiagnostics {
                sensor_clock_us: None,
                total_events: None,
                positive_events: None,
                negative_events: None,
                total_rate_hz: None,
                positive_rate_hz: None,
                negative_rate_hz: None,
                backlog: None,
                dropped_packets: None,
                dropped_packets_available: false,
                delivery_latency_ms: None,
                driver_status_available: false,
            },
            recording: capture_protocol::RecordingDiagnostics {
                phase,
                path: None,
                bytes_written: None,
                events_written: None,
                triggers_written: None,
                queue_bytes: None,
                finalized: false,
                error: None,
                outcome: capture_protocol::wire::RecordingOutcome::Unknown,
                raw_evidence: Default::default(),
                derived_mcap: Default::default(),
            },
            preview: capture_protocol::PreviewDiagnostics {
                display_adjustment: None,
                sequence: None,
                fps: None,
                accumulation_ms: None,
                paused: false,
                skipped_batches: None,
                processing_ms: None,
            },
            visualization: capture_protocol::VisualizationDiagnostics {
                phase: None,
                sampled_events: None,
                skipped_batches: None,
                queue_bytes: None,
                error: None,
            },
            session_generation: 0,
            diagnostic_sequence: 0,
            piezo: Default::default(),
        }
    }

    #[test]
    fn supervisor_routes_hot_pixel_baselines_with_generation_correlation() {
        let supervisor = Supervisor::new();
        let (sender, receiver) = mpsc::sync_channel(8);
        *supervisor.control.lock().unwrap() = Some(sender);
        *supervisor.inner.lock().unwrap() = Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Camera),
            camera_ready: true,
            diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
            ..Snapshot::default()
        };

        let generation = supervisor.start_hot_pixel_baseline().unwrap();
        assert_eq!(generation, 1);
        let Control::HotPixelBaseline(packet, sent_generation) = receiver.try_recv().unwrap()
        else {
            panic!("production supervisor did not enqueue a hot-pixel start command");
        };
        assert_eq!(sent_generation, generation);
        let envelope = capture_protocol_core::decode_envelope(&packet).unwrap();
        let command =
            capture_protocol_core::decode_command(envelope.payload_as_command().unwrap()).unwrap();
        assert_eq!(
            command.kind,
            capture_protocol::wire::CommandKind::StartHotPixelBaseline
        );
        assert_eq!(command.baseline_generation, generation);
        let snapshot = supervisor.snapshot();
        assert_eq!(snapshot.hot_pixel.requested_generation(), generation);
        assert_eq!(snapshot.hot_pixel.awaiting_generation(), Some(generation));
        assert!(snapshot.hot_pixel.latest_report.is_none());

        let stopped_generation = supervisor.stop_hot_pixel_baseline().unwrap();
        assert_eq!(stopped_generation, generation);
        let Control::HotPixelBaseline(packet, sent_generation) = receiver.try_recv().unwrap()
        else {
            panic!("production supervisor did not enqueue a hot-pixel stop command");
        };
        assert_eq!(sent_generation, generation);
        let envelope = capture_protocol_core::decode_envelope(&packet).unwrap();
        let command =
            capture_protocol_core::decode_command(envelope.payload_as_command().unwrap()).unwrap();
        assert_eq!(
            command.kind,
            capture_protocol::wire::CommandKind::StopHotPixelBaseline
        );
        assert_eq!(command.baseline_generation, generation);
        assert!(supervisor.snapshot().hot_pixel.stop_requested());
        assert!(
            supervisor
                .stop_hot_pixel_baseline()
                .unwrap_err()
                .contains("already finishing")
        );
    }

    #[test]
    fn supervisor_rejects_hot_pixel_baselines_without_a_ready_idle_camera() {
        let supervisor = Supervisor::new();
        let (sender, receiver) = mpsc::sync_channel(8);
        *supervisor.control.lock().unwrap() = Some(sender);
        let mut snapshot = Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Camera),
            camera_ready: true,
            diagnostics: Some(diagnostics_with_recording_phase(Some(
                RecordingPhase::Recording,
            ))),
            ..Snapshot::default()
        };
        *supervisor.inner.lock().unwrap() = snapshot.clone();
        assert!(
            supervisor
                .start_hot_pixel_baseline()
                .unwrap_err()
                .contains("recording")
        );

        snapshot.diagnostics = None;
        *supervisor.inner.lock().unwrap() = snapshot.clone();
        assert!(supervisor.start_hot_pixel_baseline().is_err());

        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle)));
        snapshot.source = Some(capture_protocol::Source::Replay);
        *supervisor.inner.lock().unwrap() = snapshot.clone();
        assert!(
            supervisor
                .start_hot_pixel_baseline()
                .unwrap_err()
                .contains("camera")
        );

        snapshot.source = Some(capture_protocol::Source::Camera);
        snapshot.camera_ready = false;
        *supervisor.inner.lock().unwrap() = snapshot;
        assert!(supervisor.start_hot_pixel_baseline().is_err());
        assert!(receiver.try_recv().is_err());
    }

    fn hot_pixel_report_fixture(
        generation: u64,
        status: capture_protocol::wire::HotPixelBaselineStatus,
    ) -> HotPixelBaselineReport {
        let profile = native_stream_types::EVK4_HOT_PIXEL_PROFILE;
        HotPixelBaselineReport {
            status,
            generation,
            sensor_width: profile.mask.sensor_width,
            sensor_height: profile.mask.sensor_height,
            start_sensor_time_us: 0,
            end_sensor_time_us: 1_000_000,
            window_duration_us: 1_000_000,
            sampled_event_count: 10_000,
            median_rate_hz: 1.0,
            threshold_rate_hz: 100.0,
            candidate_count: 0,
            overflow_count: 0,
            candidates: Vec::new(),
            profile: capture_protocol::HotPixelProfileState::Active(profile),
            pixel_mask: vec![0; profile.mask.word_count],
        }
    }

    fn running_hot_pixel_baseline(
        generation: u64,
        latest_report: Option<HotPixelBaselineReport>,
    ) -> HotPixelBaselineState {
        HotPixelBaselineState {
            lifecycle: HotPixelBaselineLifecycle::Running {
                generation,
                stop_requested: false,
            },
            next_generation: generation.saturating_add(1),
            latest_report,
        }
    }

    #[test]
    fn hot_pixel_baseline_lifecycle_rejects_invalid_transitions_and_keeps_report_history() {
        let mut state = HotPixelBaselineState::default();
        assert_eq!(
            state.request_stop(),
            Err(HotPixelBaselineStopError::NotRunning)
        );
        assert_eq!(state.request_start(), Ok(1));
        assert_eq!(
            state.request_start(),
            Err(HotPixelBaselineStartError::AlreadyRunning { generation: 1 })
        );
        assert_eq!(state.request_stop(), Ok(1));
        assert!(state.stop_requested());
        assert_eq!(
            state.request_stop(),
            Err(HotPixelBaselineStopError::AlreadyStopping { generation: 1 })
        );
        assert_eq!(
            state.accept_report(&hot_pixel_report_fixture(
                1,
                capture_protocol::wire::HotPixelBaselineStatus::Running
            )),
            HotPixelBaselineReportDisposition::Transitioned
        );
        let completed =
            hot_pixel_report_fixture(1, capture_protocol::wire::HotPixelBaselineStatus::Completed);
        assert_eq!(
            state.accept_report(&completed),
            HotPixelBaselineReportDisposition::Transitioned
        );
        assert_eq!(
            state.lifecycle,
            HotPixelBaselineLifecycle::Completed {
                report: completed.clone()
            }
        );
        assert!(state.report_is_current());
        assert_eq!(
            state.accept_report(&completed),
            HotPixelBaselineReportDisposition::Recorded
        );
        assert_eq!(
            state.accept_report(&hot_pixel_report_fixture(
                0,
                capture_protocol::wire::HotPixelBaselineStatus::Completed
            )),
            HotPixelBaselineReportDisposition::InvalidGeneration
        );
        assert_eq!(state.request_start(), Ok(2));
        assert_eq!(
            state.accept_report(&hot_pixel_report_fixture(
                2,
                capture_protocol::wire::HotPixelBaselineStatus::Running
            )),
            HotPixelBaselineReportDisposition::Transitioned
        );
        assert_eq!(
            state.accept_report(&hot_pixel_report_fixture(
                1,
                capture_protocol::wire::HotPixelBaselineStatus::Completed
            )),
            HotPixelBaselineReportDisposition::StaleGeneration
        );
        assert!(state.fail(2, "delivery failed"));
        assert_eq!(state.failure_message(), Some("delivery failed"));
        assert!(!state.fail(2, "second failure"));
        assert_eq!(state.request_start(), Ok(3));
        let cancellation = state
            .cancel(HotPixelBaselineCancellationReason::SourceNotReady)
            .expect("running baseline cancels");
        assert_eq!(cancellation.generation, 3);
        assert_eq!(
            state.accept_report(&hot_pixel_report_fixture(
                3,
                capture_protocol::wire::HotPixelBaselineStatus::Completed
            )),
            HotPixelBaselineReportDisposition::CancelledGeneration
        );
        assert!(state.latest_report.as_ref().is_some_and(|report| {
            report.status == capture_protocol::wire::HotPixelBaselineStatus::Cancelled
        }));
        assert_eq!(state.requested_generation(), 3);
    }

    #[test]
    fn hot_pixel_calibration_current_requires_matching_post_mask_evidence() {
        let mut state = HotPixelCalibrationState::default();
        assert_eq!(
            state.status(),
            HotPixelCalibrationStatus::Unavailable(
                HotPixelCalibrationUnavailableReason::NoBaseline
            )
        );
        assert!(!state.is_current());
        state.begin_application(hot_pixel_calibration_record());
        assert_eq!(
            state.status(),
            HotPixelCalibrationStatus::AwaitingVerification
        );
        assert!(state.current_post_mask_report().is_none());
        assert!(!state.attach_post_mask_report(
            &hot_pixel_calibration_report(8, &[]),
            Some(51),
            Some(&hot_pixel_calibration_words()),
            9
        ));
        assert!(state.attach_post_mask_report(
            &hot_pixel_calibration_report(9, &[]),
            Some(51),
            Some(&hot_pixel_calibration_words()),
            9
        ));
        assert!(state.is_current());
        assert_eq!(state.current_post_mask_report().unwrap().generation, 9);
        state.invalidate(HotPixelCalibrationInvalidationReason::MaskChanged);
        assert!(!state.is_current());
        assert!(state.current_post_mask_report().is_none());
        assert!(state.record().is_some());
        assert_eq!(
            state.status(),
            HotPixelCalibrationStatus::Invalidated(
                HotPixelCalibrationInvalidationReason::MaskChanged
            )
        );
    }

    #[test]
    fn supervisor_accepts_only_newer_hot_pixel_reports_and_clears_awaiting_on_terminal_status() {
        let mut snapshot = Snapshot {
            hot_pixel: HotPixelBaselineState {
                lifecycle: HotPixelBaselineLifecycle::Running {
                    generation: 5,
                    stop_requested: false,
                },
                next_generation: 6,
                latest_report: None,
            },
            ..Snapshot::default()
        };
        assert!(accept_hot_pixel_baseline_report(
            &mut snapshot,
            hot_pixel_report_fixture(5, capture_protocol::wire::HotPixelBaselineStatus::Running)
        ));
        assert_eq!(snapshot.hot_pixel.awaiting_generation(), Some(5));
        assert!(!accept_hot_pixel_baseline_report(
            &mut snapshot,
            hot_pixel_report_fixture(4, capture_protocol::wire::HotPixelBaselineStatus::Completed)
        ));
        assert_eq!(
            snapshot.hot_pixel.latest_report.as_ref().unwrap().status,
            capture_protocol::wire::HotPixelBaselineStatus::Running
        );
        assert!(accept_hot_pixel_baseline_report(
            &mut snapshot,
            hot_pixel_report_fixture(5, capture_protocol::wire::HotPixelBaselineStatus::Completed)
        ));
        assert_eq!(snapshot.hot_pixel.awaiting_generation(), None);
        assert!(!snapshot.hot_pixel.stop_requested());
        assert!(snapshot.hot_pixel.report_is_current());
        assert!(accept_hot_pixel_baseline_report(
            &mut snapshot,
            hot_pixel_report_fixture(6, capture_protocol::wire::HotPixelBaselineStatus::Completed)
        ));
        assert_eq!(
            snapshot
                .hot_pixel
                .latest_report
                .as_ref()
                .unwrap()
                .generation,
            6
        );
        assert!(!snapshot.hot_pixel.report_is_current());
    }

    fn hot_pixel_calibration_report(
        generation: u64,
        candidates: &[(u16, u16)],
    ) -> HotPixelBaselineReport {
        let mut report = hot_pixel_report_fixture(
            generation,
            capture_protocol::wire::HotPixelBaselineStatus::Completed,
        );
        report.candidates = candidates
            .iter()
            .map(|(x, y)| capture_protocol::HotPixelCandidateReport {
                x: *x,
                y: *y,
                event_count: 500,
                rate_hz: 5.0,
            })
            .collect();
        report.candidate_count = report.candidates.len() as u32;
        report
    }

    fn hot_pixel_calibration_words() -> Vec<u64> {
        let profile = native_stream_types::EVK4_HOT_PIXEL_PROFILE;
        let mut words = vec![0_u64; profile.mask.word_count];
        profile
            .mask
            .place_pixel(&mut words, 0, 17, 23)
            .expect("slot zero packs");
        profile
            .mask
            .place_pixel(&mut words, 1, 1167, 601)
            .expect("slot one packs");
        words
    }

    fn hot_pixel_calibration_slots() -> Vec<HotPixelCalibrationSlot> {
        vec![
            HotPixelCalibrationSlot {
                slot: 0,
                x: 17,
                y: 23,
            },
            HotPixelCalibrationSlot {
                slot: 1,
                x: 1167,
                y: 601,
            },
        ]
    }

    fn hot_pixel_calibration_record() -> HotPixelCalibrationRecord {
        HotPixelCalibrationRecord {
            pre_mask_report: hot_pixel_calibration_report(7, &[(17, 23), (1167, 601)]),
            pre_mask_generation: 7,
            selected_slots: hot_pixel_calibration_slots(),
            applied_mask_words: hot_pixel_calibration_words(),
            configuration_request_id: 2,
            applied_session_generation: 51,
            reopened_session_generation: None,
            verification_floor_generation: 7,
        }
    }

    fn hot_pixel_calibration_state(post_mask_generation: Option<u64>) -> HotPixelCalibrationState {
        let record = hot_pixel_calibration_record();
        let evidence = match post_mask_generation {
            Some(generation) => HotPixelCalibrationEvidence::Current {
                record: Box::new(record),
                post_mask_report: Box::new(hot_pixel_calibration_report(generation, &[])),
            },
            None => HotPixelCalibrationEvidence::AwaitingVerification {
                record: Box::new(record),
            },
        };
        HotPixelCalibrationState { evidence }
    }

    fn hot_pixel_calibration_snapshot(
        session_generation: u64,
        active_words: Vec<u64>,
        calibration: HotPixelCalibrationState,
    ) -> Snapshot {
        let configuration = DeviceSensorConfiguration {
            pixel_mask: active_words,
            ..DeviceSensorConfiguration::default()
        };
        let mut state = initial_state(session_generation, RecordingPhase::Idle);
        state.request_id = 1;
        state.acknowledged_request_id = 1;
        state.requested = configuration.clone();
        state.current = Some(configuration.clone());
        state.current_origin = ValueOrigin::ApplicationShadow;
        state.applied = Some(configuration.clone());
        state.applied_origin = ValueOrigin::ApplicationShadow;
        state.apply_status = ApplyStatus::AppliedUnverified;
        state.readback_mode = ReadbackMode::ApplicationShadow;
        Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Camera),
            camera_ready: true,
            diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
            device_capabilities: Some(
                configuration::evk4_device_capabilities("0.17.0", None).unwrap(),
            ),
            configuration_state: Some(state),
            acknowledged_configuration: Some(configuration),
            hot_pixel: HotPixelBaselineState {
                lifecycle: HotPixelBaselineLifecycle::Completed {
                    report: hot_pixel_calibration_report(7, &[(17, 23), (1167, 601)]),
                },
                next_generation: 8,
                latest_report: Some(hot_pixel_calibration_report(7, &[(17, 23), (1167, 601)])),
            },
            hot_pixel_calibration: calibration,
            ..Snapshot::default()
        }
    }

    #[test]
    fn hot_pixel_calibration_apply_submission_invalidates_and_retains_exact_mask() {
        let calibration = hot_pixel_calibration_state(Some(9));
        let snapshot =
            hot_pixel_calibration_snapshot(51, hot_pixel_calibration_words(), calibration);
        let supervisor = Supervisor::new();
        let (sender, _receiver) = mpsc::sync_channel(8);
        *supervisor.control.lock().unwrap() = Some(sender);
        *supervisor.inner.lock().unwrap() = snapshot.clone();
        let mut draft = snapshot.configuration_state.clone().unwrap();
        draft.requested.biases.diff_on = draft.requested.biases.diff_on.saturating_add(1);
        supervisor.submit_configuration_state(draft).unwrap();
        let invalidated = supervisor.snapshot();
        assert_eq!(
            invalidated.hot_pixel_calibration.status(),
            HotPixelCalibrationStatus::Invalidated(
                HotPixelCalibrationInvalidationReason::ConfigurationApplySubmitted
            )
        );
        assert!(!invalidated.hot_pixel_calibration.is_current());
        assert!(
            invalidated
                .hot_pixel_calibration
                .current_post_mask_report()
                .is_none()
        );
        let record = invalidated.hot_pixel_calibration.record().unwrap();
        assert_eq!(record.applied_mask_words, hot_pixel_calibration_words());

        let supervisor = Supervisor::new();
        let (sender, _receiver) = mpsc::sync_channel(8);
        *supervisor.control.lock().unwrap() = Some(sender);
        let snapshot = hot_pixel_calibration_snapshot(
            51,
            vec![0; native_stream_types::EVK4_HOT_PIXEL_PROFILE.mask.word_count],
            HotPixelCalibrationState::default(),
        );
        *supervisor.inner.lock().unwrap() = snapshot.clone();
        let mut state = snapshot.configuration_state.clone().unwrap();
        state.requested.pixel_mask = hot_pixel_calibration_words();
        let application = HotPixelMaskApplication {
            pre_mask_report: hot_pixel_calibration_report(7, &[(17, 23), (1167, 601)]),
            selected_slots: hot_pixel_calibration_slots(),
            applied_mask_words: hot_pixel_calibration_words(),
        };
        let request_id = supervisor
            .submit_hot_pixel_mask_application(state, application)
            .unwrap();
        assert_eq!(request_id, 2);
        let recorded = supervisor.snapshot();
        assert_eq!(
            recorded.hot_pixel_calibration.status(),
            HotPixelCalibrationStatus::AwaitingVerification
        );
        assert!(!recorded.hot_pixel_calibration.is_current());
        assert!(
            recorded
                .hot_pixel_calibration
                .current_post_mask_report()
                .is_none()
        );
        let record = recorded.hot_pixel_calibration.record().unwrap();
        assert_eq!(record.configuration_request_id, request_id);
        assert_eq!(record.applied_session_generation, 51);
        assert_eq!(record.pre_mask_report.generation, 7);
        assert_eq!(record.selected_slots, hot_pixel_calibration_slots());
        assert_eq!(record.applied_mask_words, hot_pixel_calibration_words());
        assert_eq!(record.verification_floor_generation, 7);
    }

    #[test]
    fn hot_pixel_calibration_reopen_invalidates_current_evidence_and_tracks_session() {
        let calibration = hot_pixel_calibration_state(Some(9));
        let mut snapshot =
            hot_pixel_calibration_snapshot(51, hot_pixel_calibration_words(), calibration);
        snapshot.pending_configuration_request = Some((51, 2));
        snapshot.pending_camera_reopen = true;
        snapshot.configuration_state.as_mut().unwrap().request_id = 2;
        snapshot.configuration_state.as_mut().unwrap().apply_status = ApplyStatus::Pending;
        snapshot.hot_pixel_calibration.camera_reopen_submitted();
        assert_eq!(
            snapshot.hot_pixel_calibration.status(),
            HotPixelCalibrationStatus::Invalidated(
                HotPixelCalibrationInvalidationReason::CameraReopenSubmitted
            )
        );
        let mut reopened = initial_state(52, RecordingPhase::Idle);
        let configuration = DeviceSensorConfiguration {
            pixel_mask: hot_pixel_calibration_words().to_vec(),
            ..DeviceSensorConfiguration::default()
        };
        reopened.request_id = 1;
        reopened.acknowledged_request_id = 1;
        reopened.requested = configuration.clone();
        reopened.current = Some(configuration.clone());
        reopened.current_origin = ValueOrigin::ApplicationShadow;
        reopened.applied = Some(configuration.clone());
        reopened.applied_origin = ValueOrigin::ApplicationShadow;
        reopened.apply_status = ApplyStatus::AppliedUnverified;
        accept_configuration_state(&mut snapshot, reopened).unwrap();
        assert_eq!(
            snapshot.hot_pixel_calibration.status(),
            HotPixelCalibrationStatus::Invalidated(
                HotPixelCalibrationInvalidationReason::CameraReopened
            )
        );
        assert!(!snapshot.hot_pixel_calibration.is_current());
        assert!(
            snapshot
                .hot_pixel_calibration
                .current_post_mask_report()
                .is_none()
        );
        let record = snapshot.hot_pixel_calibration.record().unwrap();
        assert_eq!(record.applied_session_generation, 51);
        assert_eq!(record.reopened_session_generation, Some(52));
        assert_eq!(record.applied_mask_words, hot_pixel_calibration_words());
    }

    #[test]
    fn hot_pixel_calibration_mask_change_invalidates_current_evidence() {
        let calibration = hot_pixel_calibration_state(Some(9));
        let mut snapshot =
            hot_pixel_calibration_snapshot(51, hot_pixel_calibration_words(), calibration);
        snapshot.hot_pixel_calibration.observe_applied_mask(
            &[0; native_stream_types::EVK4_HOT_PIXEL_PROFILE.mask.word_count],
        );
        assert_eq!(
            snapshot.hot_pixel_calibration.status(),
            HotPixelCalibrationStatus::Invalidated(
                HotPixelCalibrationInvalidationReason::MaskChanged
            )
        );
        assert!(!snapshot.hot_pixel_calibration.is_current());
        assert!(
            snapshot
                .hot_pixel_calibration
                .current_post_mask_report()
                .is_none()
        );
    }

    #[test]
    fn hot_pixel_calibration_session_generation_change_invalidates() {
        let calibration = hot_pixel_calibration_state(Some(9));
        let mut snapshot =
            hot_pixel_calibration_snapshot(51, hot_pixel_calibration_words(), calibration);
        assert!(
            accept_configuration_state(&mut snapshot, initial_state(52, RecordingPhase::Idle))
                .is_err()
        );
        assert_eq!(
            snapshot.hot_pixel_calibration.status(),
            HotPixelCalibrationStatus::Invalidated(
                HotPixelCalibrationInvalidationReason::SessionGenerationChanged
            )
        );
        assert!(!snapshot.hot_pixel_calibration.is_current());
        assert!(
            snapshot
                .hot_pixel_calibration
                .current_post_mask_report()
                .is_none()
        );
    }

    #[test]
    fn hot_pixel_calibration_rejects_stale_and_pre_apply_reports_as_verification() {
        let calibration = hot_pixel_calibration_state(None);
        let mut snapshot =
            hot_pixel_calibration_snapshot(51, hot_pixel_calibration_words(), calibration);
        assert!(
            snapshot
                .hot_pixel_calibration
                .current_post_mask_report()
                .is_none()
        );
        let pre_apply_report = hot_pixel_calibration_report(7, &[(17, 23), (1167, 601)]);
        assert!(!attach_hot_pixel_calibration_verification(
            &mut snapshot,
            &pre_apply_report
        ));
        assert!(!attach_hot_pixel_calibration_verification(
            &mut snapshot,
            &hot_pixel_calibration_report(6, &[])
        ));
        assert!(!attach_hot_pixel_calibration_verification(
            &mut snapshot,
            &hot_pixel_calibration_report(8, &[])
        ));
        let mut running = hot_pixel_calibration_report(8, &[]);
        running.status = capture_protocol::wire::HotPixelBaselineStatus::Running;
        assert!(!attach_hot_pixel_calibration_verification(
            &mut snapshot,
            &running
        ));
        assert!(
            snapshot
                .hot_pixel_calibration
                .current_post_mask_report()
                .is_none()
        );
        snapshot.hot_pixel.lifecycle = HotPixelBaselineLifecycle::Running {
            generation: 8,
            stop_requested: false,
        };
        snapshot.hot_pixel.next_generation = 9;
        let verification = hot_pixel_calibration_report(8, &[]);
        assert!(attach_hot_pixel_calibration_verification(
            &mut snapshot,
            &verification
        ));
        assert!(snapshot.hot_pixel_calibration.is_current());
        assert_eq!(
            snapshot
                .hot_pixel_calibration
                .current_post_mask_report()
                .unwrap()
                .generation,
            8
        );
        let record = snapshot.hot_pixel_calibration.record().unwrap();
        assert_eq!(record.pre_mask_report.generation, 7);
    }

    #[test]
    fn supervisor_hot_pixel_delivery_failure_clears_awaiting_and_reports_the_reason() {
        let mut snapshot = Snapshot {
            hot_pixel: HotPixelBaselineState {
                lifecycle: HotPixelBaselineLifecycle::Running {
                    generation: 9,
                    stop_requested: false,
                },
                next_generation: 10,
                latest_report: None,
            },
            ..Snapshot::default()
        };
        fail_hot_pixel_request(
            &mut snapshot,
            9,
            "hot-pixel baseline command delivery failed",
        );
        assert_eq!(snapshot.hot_pixel.awaiting_generation(), None);
        assert_eq!(
            snapshot.hot_pixel.failure_message(),
            Some("hot-pixel baseline command delivery failed")
        );
    }

    #[test]
    fn supervisor_camera_reopen_cancels_active_hot_pixel_baseline() {
        let supervisor = Supervisor::new();
        let state = initial_state(78, RecordingPhase::Idle);
        let (sender, receiver) = mpsc::sync_channel(8);
        *supervisor.control.lock().unwrap() = Some(sender);
        *supervisor.inner.lock().unwrap() = Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Camera),
            camera_ready: true,
            diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
            device_capabilities: Some(
                configuration::evk4_device_capabilities("0.17.0", None).unwrap(),
            ),
            configuration_state: Some(state.clone()),
            hot_pixel: running_hot_pixel_baseline(
                12,
                Some(hot_pixel_report_fixture(
                    12,
                    capture_protocol::wire::HotPixelBaselineStatus::Running,
                )),
            ),
            ..Snapshot::default()
        };
        let mut draft = state;
        draft.requested.clock = capture_protocol::wire::ClockValue::External;
        supervisor.submit_camera_reopen_state(draft).unwrap();
        let Control::Configuration(_, generation, request_id) = receiver.try_recv().unwrap() else {
            panic!("camera reopen did not enqueue the configuration request");
        };
        assert_eq!((generation, request_id), (78, 2));
        let Control::HotPixelBaseline(packet, cancelled_generation) = receiver.try_recv().unwrap()
        else {
            panic!("camera reopen did not enqueue the hot-pixel stop");
        };
        assert_eq!(cancelled_generation, 12);
        let envelope = capture_protocol_core::decode_envelope(&packet).unwrap();
        let command =
            capture_protocol_core::decode_command(envelope.payload_as_command().unwrap()).unwrap();
        assert_eq!(
            command.kind,
            capture_protocol::wire::CommandKind::StopHotPixelBaseline
        );
        assert_eq!(command.baseline_generation, 12);

        let mut snapshot = supervisor.snapshot();
        assert_eq!(snapshot.hot_pixel.awaiting_generation(), None);
        assert!(!snapshot.hot_pixel.stop_requested());
        assert_eq!(snapshot.hot_pixel.requested_generation(), 12);
        let cancellation = snapshot.hot_pixel.cancellation().unwrap();
        assert_eq!(cancellation.generation, 12);
        assert_eq!(
            cancellation.reason,
            HotPixelBaselineCancellationReason::CameraReopen
        );
        let report = snapshot.hot_pixel.latest_report.clone().unwrap();
        assert_eq!(report.generation, 12);
        assert_eq!(
            report.status,
            capture_protocol::wire::HotPixelBaselineStatus::Cancelled
        );
        assert!(snapshot.hot_pixel.report_is_current());
        assert!(!accept_hot_pixel_baseline_report(
            &mut snapshot,
            hot_pixel_report_fixture(
                12,
                capture_protocol::wire::HotPixelBaselineStatus::Completed
            )
        ));
        assert_eq!(
            snapshot.hot_pixel.latest_report.as_ref().unwrap().status,
            capture_protocol::wire::HotPixelBaselineStatus::Cancelled
        );
    }

    #[test]
    fn supervisor_session_generation_change_cancels_active_hot_pixel_baseline() {
        let mut snapshot = Snapshot {
            configuration_state: Some(initial_state(51, RecordingPhase::Idle)),
            hot_pixel: running_hot_pixel_baseline(
                17,
                Some(hot_pixel_report_fixture(
                    17,
                    capture_protocol::wire::HotPixelBaselineStatus::Running,
                )),
            ),
            ..Snapshot::default()
        };
        assert!(
            accept_configuration_state(&mut snapshot, initial_state(52, RecordingPhase::Idle))
                .is_err()
        );
        assert_eq!(snapshot.hot_pixel.awaiting_generation(), None);
        let cancellation = snapshot.hot_pixel.cancellation().unwrap();
        assert_eq!(cancellation.generation, 17);
        assert_eq!(
            cancellation.reason,
            HotPixelBaselineCancellationReason::SessionGenerationChanged
        );
        let report = snapshot.hot_pixel.latest_report.unwrap();
        assert_eq!(report.generation, 17);
        assert_eq!(
            report.status,
            capture_protocol::wire::HotPixelBaselineStatus::Cancelled
        );
    }

    #[test]
    fn supervisor_source_loss_cancels_active_hot_pixel_baseline() {
        let inner = Arc::new(Mutex::new(Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Camera),
            camera_ready: true,
            hot_pixel: running_hot_pixel_baseline(
                23,
                Some(hot_pixel_report_fixture(
                    23,
                    capture_protocol::wire::HotPixelBaselineStatus::Running,
                )),
            ),
            ..Snapshot::default()
        }));
        let notifications = Arc::new(NotificationRegistry::default());
        set(&inner, &notifications, |snapshot| {
            snapshot.phase = Phase::Stopping;
        });
        let snapshot = inner.lock().unwrap();
        assert_eq!(snapshot.hot_pixel.awaiting_generation(), None);
        let cancellation = snapshot.hot_pixel.cancellation().unwrap();
        assert_eq!(cancellation.generation, 23);
        assert_eq!(
            cancellation.reason,
            HotPixelBaselineCancellationReason::SourceNotReady
        );
        let report = snapshot.hot_pixel.latest_report.as_ref().unwrap();
        assert_eq!(report.generation, 23);
        assert_eq!(
            report.status,
            capture_protocol::wire::HotPixelBaselineStatus::Cancelled
        );
    }

    #[test]
    fn supervisor_normal_hot_pixel_stop_accepts_the_completed_report() {
        let supervisor = Supervisor::new();
        let (sender, receiver) = mpsc::sync_channel(8);
        *supervisor.control.lock().unwrap() = Some(sender);
        *supervisor.inner.lock().unwrap() = Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Camera),
            camera_ready: true,
            diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
            ..Snapshot::default()
        };
        let generation = supervisor.start_hot_pixel_baseline().unwrap();
        let Control::HotPixelBaseline(_, started_generation) = receiver.try_recv().unwrap() else {
            panic!("hot-pixel start was not enqueued");
        };
        assert_eq!(started_generation, generation);
        assert_eq!(supervisor.stop_hot_pixel_baseline().unwrap(), generation);
        let Control::HotPixelBaseline(packet, stopped_generation) = receiver.try_recv().unwrap()
        else {
            panic!("hot-pixel stop was not enqueued");
        };
        assert_eq!(stopped_generation, generation);
        let envelope = capture_protocol_core::decode_envelope(&packet).unwrap();
        let command =
            capture_protocol_core::decode_command(envelope.payload_as_command().unwrap()).unwrap();
        assert_eq!(
            command.kind,
            capture_protocol::wire::CommandKind::StopHotPixelBaseline
        );
        let mut snapshot = supervisor.snapshot();
        assert!(snapshot.hot_pixel.stop_requested());
        assert!(accept_hot_pixel_baseline_report(
            &mut snapshot,
            hot_pixel_report_fixture(
                generation,
                capture_protocol::wire::HotPixelBaselineStatus::Completed
            )
        ));
        assert_eq!(snapshot.hot_pixel.awaiting_generation(), None);
        assert!(!snapshot.hot_pixel.stop_requested());
        assert!(snapshot.hot_pixel.cancellation().is_none());
        assert_eq!(
            snapshot.hot_pixel.latest_report.as_ref().unwrap().status,
            capture_protocol::wire::HotPixelBaselineStatus::Completed
        );
        assert!(snapshot.hot_pixel.report_is_current());
    }

    fn calibrated_recording_context() -> RecordingContext {
        RecordingContext {
            intent: recording_context::RecordingIntent::ResearchDeclared,
            loading_mode: recording_context::LoadingMode::Pressure,
            skin_sample: recording_context::ContextValue::Known(
                "calibrated recording fixture".into(),
            ),
            ..Default::default()
        }
    }

    fn calibrated_recording_plan() -> CalibratedRecordingPlan {
        CalibratedRecordingPlan {
            destination: "state-machine.mcap".into(),
            accumulation_ms: 50,
            recording_context: calibrated_recording_context(),
            selection: HotPixelMaskSelection::Dominant,
            verify_post_mask: true,
            start_recording: true,
            session_generation: 51,
            profile: native_stream_types::EVK4_HOT_PIXEL_PROFILE,
        }
    }

    fn calibrated_recording_mask() -> CalibratedRecordingMask {
        CalibratedRecordingMask {
            baseline_generation: 7,
            selected_slots: vec![HotPixelCalibrationSlot {
                slot: 0,
                x: 1167,
                y: 601,
            }],
            words: expected_dominant_mask(1167, 601),
            profile: native_stream_types::EVK4_HOT_PIXEL_PROFILE,
        }
    }

    #[test]
    fn calibrated_recording_state_rejects_invalid_transitions_and_preserves_its_plan() {
        let mut idle = CalibratedRecordingState::default();
        assert_eq!(idle.stage(), CalibratedRecordingStage::Idle);
        assert!(!idle.is_active());
        assert!(idle.plan().is_none());
        assert_eq!(
            idle.begin_baseline(7, Instant::now()),
            Err(CalibratedRecordingTransitionError::NotActive)
        );
        assert_eq!(
            idle.cancel(CalibratedRecordingCancellation {
                stage: CalibratedRecordingFailureStage::Baseline,
                reason: CalibratedRecordingCancellationReason::OperatorRequested,
            }),
            Err(CalibratedRecordingTransitionError::NotActive)
        );

        let plan = calibrated_recording_plan();
        let mask = calibrated_recording_mask();
        let mut state = CalibratedRecordingState::preserve(plan.clone());
        assert!(state.is_active());
        assert_eq!(state.stage(), CalibratedRecordingStage::Baseline);
        assert_eq!(state.plan(), Some(&plan));
        assert!(state.mask().is_none());
        assert!(state.baseline_deadline().is_none());
        assert_eq!(
            state.submit_reopen((51, 2), mask.clone()),
            Err(CalibratedRecordingTransitionError::InvalidTransition(
                CalibratedRecordingStage::Baseline
            ))
        );
        assert_eq!(
            state.request_stop(7),
            Err(CalibratedRecordingTransitionError::InvalidTransition(
                CalibratedRecordingStage::Baseline
            ))
        );

        state.begin_baseline(7, Instant::now()).unwrap();
        assert_eq!(state.baseline_generation(), Some(7));
        assert!(state.baseline_deadline().is_some());
        assert_eq!(
            state.begin_baseline(8, Instant::now()),
            Err(CalibratedRecordingTransitionError::InvalidTransition(
                CalibratedRecordingStage::Baseline
            ))
        );
        assert_eq!(
            state.request_stop(8),
            Err(CalibratedRecordingTransitionError::InvalidTransition(
                CalibratedRecordingStage::Baseline
            ))
        );
        state.request_stop(7).unwrap();
        assert_eq!(state.stage(), CalibratedRecordingStage::Baseline);
        assert_eq!(state.baseline_generation(), Some(7));

        state.submit_mask_apply((51, 2), mask.clone()).unwrap();
        assert_eq!(state.stage(), CalibratedRecordingStage::Apply);
        assert_eq!(state.mask(), Some(&mask));
        assert_eq!(
            state.begin_verification(8, Instant::now(), mask.clone()),
            Err(CalibratedRecordingTransitionError::InvalidTransition(
                CalibratedRecordingStage::Apply
            ))
        );
        state.submit_reopen((51, 2), mask.clone()).unwrap();
        assert_eq!(state.stage(), CalibratedRecordingStage::Reopen);
        state
            .begin_verification(8, Instant::now(), mask.clone())
            .unwrap();
        assert_eq!(state.stage(), CalibratedRecordingStage::Verification);
        assert_eq!(state.verification_generation(), Some(8));
        assert_eq!(
            state.complete_recording_start(mask.clone()),
            Err(CalibratedRecordingTransitionError::InvalidTransition(
                CalibratedRecordingStage::Verification
            ))
        );
        state.begin_recording_start(mask.clone()).unwrap();
        assert_eq!(state.stage(), CalibratedRecordingStage::RecordingStart);
        assert_eq!(
            state.complete_verification(mask.clone()),
            Err(CalibratedRecordingTransitionError::InvalidTransition(
                CalibratedRecordingStage::RecordingStart
            ))
        );
        state.complete_recording_start(mask.clone()).unwrap();
        assert_eq!(state.stage(), CalibratedRecordingStage::Completed);
        assert!(!state.is_active());
        assert_eq!(state.plan(), Some(&plan));
        assert_eq!(state.mask(), Some(&mask));
        assert!(state.failure().is_none());
        assert!(state.cancellation().is_none());
        assert_eq!(
            state.fail(CalibratedRecordingFailure {
                stage: CalibratedRecordingFailureStage::Baseline,
                reason: CalibratedRecordingFailureReason::BaselineCommandFailed,
                detail: String::new(),
            }),
            Err(CalibratedRecordingTransitionError::NotActive)
        );

        let mut cancelled = CalibratedRecordingState::preserve(plan);
        let cancellation = CalibratedRecordingCancellation {
            stage: CalibratedRecordingFailureStage::Baseline,
            reason: CalibratedRecordingCancellationReason::OperatorRequested,
        };
        cancelled.cancel(cancellation.clone()).unwrap();
        assert_eq!(cancelled.stage(), CalibratedRecordingStage::Cancelled);
        assert_eq!(cancelled.cancellation(), Some(&cancellation));
        assert!(cancelled.plan().is_some());
        assert!(cancelled.mask().is_none());
    }

    fn calibrated_recording_base(context: RecordingContext) -> Snapshot {
        let configuration = DeviceSensorConfiguration::default();
        let mut state = initial_state(51, RecordingPhase::Idle);
        state.request_id = 1;
        state.acknowledged_request_id = 1;
        state.requested = configuration.clone();
        state.current = Some(configuration.clone());
        state.current_origin = ValueOrigin::ApplicationShadow;
        state.applied = Some(configuration.clone());
        state.applied_origin = ValueOrigin::ApplicationShadow;
        state.apply_status = ApplyStatus::AppliedUnverified;
        state.readback_mode = ReadbackMode::ApplicationShadow;
        Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Camera),
            camera_ready: true,
            diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
            device_capabilities: Some(
                configuration::evk4_device_capabilities("0.17.0", None).unwrap(),
            ),
            configuration_state: Some(state),
            acknowledged_configuration: Some(configuration),
            recording_context: context,
            ..Snapshot::default()
        }
    }

    struct CalibratedRecordingHarness {
        supervisor: Supervisor,
        receiver: Receiver<Control>,
        context: RecordingContext,
    }

    impl CalibratedRecordingHarness {
        fn new() -> Self {
            let supervisor = Supervisor::new();
            let context = calibrated_recording_context();
            let receiver =
                supervisor.install_test_control_channel(calibrated_recording_base(context.clone()));
            Self {
                supervisor,
                receiver,
                context,
            }
        }

        fn start(&self, destination: &str) {
            self.supervisor
                .start_calibrated_recording(
                    destination.into(),
                    50,
                    HotPixelMaskSelection::Dominant,
                    true,
                    true,
                )
                .unwrap();
        }

        fn start_without_verification(&self, destination: &str) {
            self.supervisor
                .start_calibrated_recording(
                    destination.into(),
                    50,
                    HotPixelMaskSelection::Dominant,
                    false,
                    true,
                )
                .unwrap();
        }

        fn start_detected(&self, destination: &str) {
            self.supervisor
                .start_calibrated_recording(
                    destination.into(),
                    50,
                    HotPixelMaskSelection::Detected,
                    true,
                    true,
                )
                .unwrap();
        }

        fn start_calibration_only(&self) {
            self.supervisor
                .start_calibrated_recording(
                    "calibration-only.mcap".into(),
                    50,
                    HotPixelMaskSelection::Detected,
                    true,
                    false,
                )
                .unwrap();
        }

        fn accept_report(&self, generation: u64, candidates: &[(u16, u16)]) {
            let mut snapshot = self.supervisor.snapshot();
            assert!(accept_hot_pixel_baseline_report(
                &mut snapshot,
                hot_pixel_calibration_report(generation, candidates)
            ));
            *self.supervisor.inner.lock().unwrap() = snapshot;
        }

        fn accept_completed_baseline(&self) -> u64 {
            let generation = self
                .supervisor
                .snapshot()
                .hot_pixel
                .awaiting_generation()
                .expect("baseline awaiting report");
            self.accept_report(generation, &[(1167, 601), (17, 23)]);
            generation
        }

        fn acknowledge_mask_apply(&self) {
            let snapshot = self.supervisor.snapshot();
            let (session_generation, request_id) = snapshot
                .pending_configuration_request
                .expect("mask apply pending");
            let mut state = snapshot.configuration_state.clone().unwrap();
            assert_eq!(
                (state.session_generation, state.request_id),
                (session_generation, request_id)
            );
            state.current = Some(state.requested.clone());
            state.current_origin = ValueOrigin::ApplicationShadow;
            state.applied = Some(state.requested.clone());
            state.applied_origin = ValueOrigin::ApplicationShadow;
            state.acknowledged_request_id = request_id;
            state.apply_status = ApplyStatus::AppliedUnverified;
            state.readback_mode = ReadbackMode::ApplicationShadow;
            state.error = None;
            self.supervisor
                .accept_worker_configuration_state_for_test(state)
                .unwrap();
        }

        fn reject_pending_configuration(&self, error: &str) {
            let snapshot = self.supervisor.snapshot();
            let (session_generation, request_id) = snapshot
                .pending_configuration_request
                .expect("configuration pending");
            let mut state = snapshot.configuration_state.clone().unwrap();
            assert_eq!(
                (state.session_generation, state.request_id),
                (session_generation, request_id)
            );
            state.acknowledged_request_id = snapshot
                .configuration_state
                .as_ref()
                .unwrap()
                .acknowledged_request_id;
            state.apply_status = ApplyStatus::Rejected;
            state.error = Some(error.into());
            let _ = self
                .supervisor
                .accept_worker_configuration_state_for_test(state);
        }

        fn acknowledge_reopen(&self) -> u64 {
            let snapshot = self.supervisor.snapshot();
            assert!(snapshot.pending_camera_reopen);
            let (_, request_id) = snapshot
                .pending_configuration_request
                .expect("reopen pending");
            let previous = snapshot.configuration_state.clone().unwrap();
            assert_eq!(previous.request_id, request_id);
            let generation = previous.session_generation + 1;
            let mut reopened = initial_state(generation, RecordingPhase::Idle);
            reopened.request_id = 1;
            reopened.acknowledged_request_id = 1;
            reopened.requested = previous.requested.clone();
            reopened.current = Some(previous.requested.clone());
            reopened.current_origin = ValueOrigin::ApplicationShadow;
            reopened.applied = Some(previous.requested.clone());
            reopened.applied_origin = ValueOrigin::ApplicationShadow;
            reopened.apply_status = ApplyStatus::AppliedUnverified;
            reopened.readback_mode = ReadbackMode::ApplicationShadow;
            self.supervisor
                .accept_worker_configuration_state_for_test(reopened)
                .unwrap();
            generation
        }
    }

    fn next_hot_pixel_control(
        receiver: &Receiver<Control>,
        expected: capture_protocol::wire::CommandKind,
    ) -> u64 {
        let Control::HotPixelBaseline(packet, generation) =
            receiver.try_recv().expect("hot-pixel control")
        else {
            panic!("expected a hot-pixel baseline control");
        };
        let envelope = capture_protocol_core::decode_envelope(&packet).unwrap();
        let command =
            capture_protocol_core::decode_command(envelope.payload_as_command().unwrap()).unwrap();
        assert_eq!(command.kind, expected);
        assert_eq!(command.baseline_generation, generation);
        generation
    }

    fn next_configuration_control(receiver: &Receiver<Control>) -> Vec<u8> {
        let Control::Configuration(packet, _, _) =
            receiver.try_recv().expect("configuration control")
        else {
            panic!("expected a configuration control");
        };
        packet
    }

    fn next_recording_start(receiver: &Receiver<Control>) -> (String, u32, RecordingContext) {
        let Control::StartRecording(packet) = receiver.try_recv().expect("recording start control")
        else {
            panic!("expected a recording start control");
        };
        let envelope = capture_protocol_core::decode_envelope(&packet).unwrap();
        let command =
            capture_protocol_core::decode_command(envelope.payload_as_command().unwrap()).unwrap();
        assert_eq!(
            command.kind,
            capture_protocol::wire::CommandKind::StartRecording
        );
        (
            command.path,
            command.accumulation_ms,
            command.recording_context.expect("recording start context"),
        )
    }

    fn expected_dominant_mask(x: u16, y: u16) -> Vec<u64> {
        let profile = native_stream_types::EVK4_HOT_PIXEL_PROFILE;
        let mut words = vec![0_u64; profile.mask.word_count];
        profile.mask.place_pixel(&mut words, 0, x, y).unwrap();
        words
    }

    #[test]
    fn calibration_only_completes_without_starting_recording() {
        let harness = CalibratedRecordingHarness::new();
        harness.start_calibration_only();
        next_hot_pixel_control(
            &harness.receiver,
            capture_protocol::wire::CommandKind::StartHotPixelBaseline,
        );
        harness.accept_completed_baseline();
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Apply)
        );
        let _apply = next_configuration_control(&harness.receiver);
        harness.acknowledge_mask_apply();
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Reopen)
        );
        let _reopen = next_configuration_control(&harness.receiver);
        harness.acknowledge_reopen();
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Verification)
        );
        let verification_generation = next_hot_pixel_control(
            &harness.receiver,
            capture_protocol::wire::CommandKind::StartHotPixelBaseline,
        );
        harness.accept_report(verification_generation, &[]);
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Completed
        );
        assert_eq!(
            harness.supervisor.calibrated_recording().stage(),
            CalibratedRecordingStage::Completed
        );
        while let Ok(control) = harness.receiver.try_recv() {
            assert!(
                !matches!(control, Control::StartRecording(_)),
                "calibration-only must not submit a recording start"
            );
        }
    }

    #[test]
    fn detected_selection_masks_every_ranked_candidate() {
        let harness = CalibratedRecordingHarness::new();
        harness.start_detected("detected-trial.mcap");
        let started = harness.supervisor.calibrated_recording();
        assert_eq!(started.stage(), CalibratedRecordingStage::Baseline);
        assert_eq!(
            started.plan().expect("plan").selection,
            HotPixelMaskSelection::Detected
        );
        next_hot_pixel_control(
            &harness.receiver,
            capture_protocol::wire::CommandKind::StartHotPixelBaseline,
        );
        harness.accept_completed_baseline();
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Apply)
        );
        let apply_packet = next_configuration_control(&harness.receiver);
        let apply =
            configuration::decode_configuration_state(&apply_packet, Some(51), Some(1), None)
                .unwrap();
        assert!(apply.requested.pixel_mask.iter().any(|word| *word != 0));
        let record = harness
            .supervisor
            .snapshot()
            .hot_pixel_calibration
            .record()
            .cloned()
            .expect("session calibration record");
        assert_eq!(record.selected_slots.len(), 2);
        assert_eq!(
            (
                record.selected_slots[0].slot,
                record.selected_slots[0].x,
                record.selected_slots[0].y
            ),
            (0, 1167, 601)
        );
        assert_eq!(
            (
                record.selected_slots[1].slot,
                record.selected_slots[1].x,
                record.selected_slots[1].y
            ),
            (1, 17, 23)
        );
    }

    #[test]
    fn hot_pixel_calibrated_recording_orders_apply_reopen_verify_and_recording_with_preserved_context()
     {
        let harness = CalibratedRecordingHarness::new();
        harness.start("calibrated-trial.mcap");
        let started = harness.supervisor.calibrated_recording();
        assert_eq!(started.stage(), CalibratedRecordingStage::Baseline);
        let started_plan = started.plan().expect("preserved plan");
        assert_eq!(started_plan.destination, "calibrated-trial.mcap");
        assert_eq!(started_plan.recording_context, harness.context);
        assert_eq!(started_plan.selection, HotPixelMaskSelection::Dominant);
        let baseline_generation = next_hot_pixel_control(
            &harness.receiver,
            capture_protocol::wire::CommandKind::StartHotPixelBaseline,
        );
        assert!(harness.receiver.try_recv().is_err());
        let blocked = harness
            .supervisor
            .start_recording("uncalibrated-trial.mcap".into(), 50)
            .unwrap_err();
        assert!(blocked.contains("Calibrate and Record"), "{blocked}");
        assert!(harness.receiver.try_recv().is_err());

        let completed_generation = harness.accept_completed_baseline();
        assert_eq!(baseline_generation, completed_generation);
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Apply)
        );
        let apply_packet = next_configuration_control(&harness.receiver);
        assert!(harness.receiver.try_recv().is_err());
        let apply =
            configuration::decode_configuration_state(&apply_packet, Some(51), Some(1), None)
                .unwrap();
        assert_eq!(
            apply.requested.pixel_mask,
            expected_dominant_mask(1167, 601)
        );
        assert_eq!(
            apply.apply_status,
            capture_protocol::wire::ApplyStatus::Pending
        );
        let record = harness
            .supervisor
            .snapshot()
            .hot_pixel_calibration
            .record()
            .cloned()
            .expect("session calibration record");
        assert_eq!(record.selected_slots.len(), 1);
        assert_eq!(
            (
                record.selected_slots[0].slot,
                record.selected_slots[0].x,
                record.selected_slots[0].y
            ),
            (0, 1167, 601)
        );
        assert_eq!(record.configuration_request_id, 2);
        assert_eq!(record.applied_session_generation, 51);

        harness.acknowledge_mask_apply();
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Reopen)
        );
        let reopen_packet = next_configuration_control(&harness.receiver);
        assert!(harness.receiver.try_recv().is_err());
        let reopen = configuration::decode_camera_reconnect_request(&reopen_packet).unwrap();
        assert_eq!(
            reopen.requested.pixel_mask,
            expected_dominant_mask(1167, 601)
        );

        let reopened_generation = harness.acknowledge_reopen();
        assert_eq!(reopened_generation, 52);
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Verification)
        );
        let verification_generation = next_hot_pixel_control(
            &harness.receiver,
            capture_protocol::wire::CommandKind::StartHotPixelBaseline,
        );
        assert_ne!(verification_generation, baseline_generation);
        assert!(harness.receiver.try_recv().is_err());

        harness.accept_report(verification_generation, &[]);
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Completed
        );
        let (destination, accumulation_ms, context) = next_recording_start(&harness.receiver);
        assert!(harness.receiver.try_recv().is_err());
        assert_eq!(destination, "calibrated-trial.mcap");
        assert_eq!(accumulation_ms, 50);
        assert_eq!(context, harness.context);
        let snapshot = harness.supervisor.snapshot();
        assert_eq!(snapshot.recorded_context, Some(harness.context.clone()));
        assert_eq!(
            snapshot.recorded_context_path.as_deref(),
            Some("calibrated-trial.mcap")
        );
        assert!(snapshot.recording_context_locked);
        assert!(snapshot.hot_pixel_calibration.is_current());
        assert_eq!(
            snapshot
                .hot_pixel_calibration
                .record()
                .unwrap()
                .reopened_session_generation,
            Some(52)
        );
        let completed = harness.supervisor.calibrated_recording();
        assert_eq!(completed.stage(), CalibratedRecordingStage::Completed);
        assert!(completed.failure().is_none());
        assert!(completed.cancellation().is_none());
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Completed
        );
        assert!(harness.receiver.try_recv().is_err());
    }

    #[test]
    fn hot_pixel_calibrated_recording_cancels_before_apply_when_the_session_changes() {
        let harness = CalibratedRecordingHarness::new();
        harness.start("cancelled-trial.mcap");
        next_hot_pixel_control(
            &harness.receiver,
            capture_protocol::wire::CommandKind::StartHotPixelBaseline,
        );
        let next_session = initial_state(52, RecordingPhase::Idle);
        assert!(
            harness
                .supervisor
                .accept_worker_configuration_state_for_test(next_session)
                .is_err()
        );
        let failure = match harness.supervisor.advance_calibrated_recording() {
            CalibratedRecordingAdvance::Failed(failure) => failure,
            other => panic!("expected a typed failure, got {other:?}"),
        };
        assert_eq!(failure.stage, CalibratedRecordingFailureStage::Baseline);
        assert_eq!(
            failure.reason,
            CalibratedRecordingFailureReason::BaselineCancelled(
                HotPixelBaselineCancellationReason::SessionGenerationChanged
            )
        );
        assert_eq!(
            harness.supervisor.calibrated_recording().stage(),
            CalibratedRecordingStage::Failed
        );
        assert!(harness.receiver.try_recv().is_err());
        assert!(
            !harness
                .supervisor
                .snapshot()
                .hot_pixel_calibration
                .is_current()
        );
    }

    #[test]
    fn hot_pixel_calibrated_recording_rejects_a_stale_pre_apply_baseline() {
        let harness = CalibratedRecordingHarness::new();
        harness.start("stale-baseline.mcap");
        let baseline_generation = next_hot_pixel_control(
            &harness.receiver,
            capture_protocol::wire::CommandKind::StartHotPixelBaseline,
        );
        let mut snapshot = harness.supervisor.snapshot();
        assert!(accept_hot_pixel_baseline_report(
            &mut snapshot,
            hot_pixel_calibration_report(baseline_generation + 1, &[(17, 23)])
        ));
        snapshot.hot_pixel.lifecycle = HotPixelBaselineLifecycle::Idle;
        *harness.supervisor.inner.lock().unwrap() = snapshot;
        let failure = match harness.supervisor.advance_calibrated_recording() {
            CalibratedRecordingAdvance::Failed(failure) => failure,
            other => panic!("expected a stale-report failure, got {other:?}"),
        };
        assert_eq!(failure.stage, CalibratedRecordingFailureStage::Baseline);
        assert_eq!(
            failure.reason,
            CalibratedRecordingFailureReason::BaselineReportStale {
                report_generation: baseline_generation + 1,
                requested_generation: baseline_generation,
            }
        );
        assert!(harness.receiver.try_recv().is_err());
        assert!(
            harness
                .supervisor
                .snapshot()
                .hot_pixel_calibration
                .record()
                .is_none()
        );
    }

    #[test]
    fn hot_pixel_calibrated_recording_rejects_a_stale_report_as_post_mask_verification() {
        let harness = CalibratedRecordingHarness::new();
        harness.start("stale-verification.mcap");
        let baseline_generation = next_hot_pixel_control(
            &harness.receiver,
            capture_protocol::wire::CommandKind::StartHotPixelBaseline,
        );
        harness.accept_completed_baseline();
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Apply)
        );
        next_configuration_control(&harness.receiver);
        harness.acknowledge_mask_apply();
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Reopen)
        );
        next_configuration_control(&harness.receiver);
        harness.acknowledge_reopen();
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Verification)
        );
        let verification_generation = next_hot_pixel_control(
            &harness.receiver,
            capture_protocol::wire::CommandKind::StartHotPixelBaseline,
        );
        let mut snapshot = harness.supervisor.snapshot();
        assert!(accept_hot_pixel_baseline_report(
            &mut snapshot,
            hot_pixel_calibration_report(baseline_generation, &[])
        ));
        snapshot.hot_pixel.lifecycle = HotPixelBaselineLifecycle::Idle;
        *harness.supervisor.inner.lock().unwrap() = snapshot;
        let failure = match harness.supervisor.advance_calibrated_recording() {
            CalibratedRecordingAdvance::Failed(failure) => failure,
            other => panic!("expected a stale verification failure, got {other:?}"),
        };
        assert_eq!(failure.stage, CalibratedRecordingFailureStage::Verification);
        assert_eq!(
            failure.reason,
            CalibratedRecordingFailureReason::VerificationReportStale {
                report_generation: baseline_generation,
                requested_generation: verification_generation,
            }
        );
        assert!(harness.receiver.try_recv().is_err());
        assert!(
            !harness
                .supervisor
                .snapshot()
                .hot_pixel_calibration
                .is_current()
        );
    }

    #[test]
    fn hot_pixel_calibrated_recording_apply_rejection_blocks_recording() {
        let harness = CalibratedRecordingHarness::new();
        harness.start("rejected-apply.mcap");
        next_hot_pixel_control(
            &harness.receiver,
            capture_protocol::wire::CommandKind::StartHotPixelBaseline,
        );
        harness.accept_completed_baseline();
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Apply)
        );
        next_configuration_control(&harness.receiver);
        harness.reject_pending_configuration("fixture rejected the mask apply");
        let failure = match harness.supervisor.advance_calibrated_recording() {
            CalibratedRecordingAdvance::Failed(failure) => failure,
            other => panic!("expected an apply failure, got {other:?}"),
        };
        assert_eq!(failure.stage, CalibratedRecordingFailureStage::Apply);
        assert_eq!(
            failure.reason,
            CalibratedRecordingFailureReason::CalibrationInvalidated(
                HotPixelCalibrationInvalidationReason::ConfigurationRejected
            )
        );
        assert!(harness.receiver.try_recv().is_err());
    }

    #[test]
    fn hot_pixel_calibrated_recording_reopen_rejection_blocks_recording() {
        let harness = CalibratedRecordingHarness::new();
        harness.start("rejected-reopen.mcap");
        next_hot_pixel_control(
            &harness.receiver,
            capture_protocol::wire::CommandKind::StartHotPixelBaseline,
        );
        harness.accept_completed_baseline();
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Apply)
        );
        next_configuration_control(&harness.receiver);
        harness.acknowledge_mask_apply();
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Reopen)
        );
        next_configuration_control(&harness.receiver);
        harness.reject_pending_configuration("fixture rejected the camera reopen");
        let failure = match harness.supervisor.advance_calibrated_recording() {
            CalibratedRecordingAdvance::Failed(failure) => failure,
            other => panic!("expected a reopen failure, got {other:?}"),
        };
        assert_eq!(failure.stage, CalibratedRecordingFailureStage::Reopen);
        assert_eq!(
            failure.reason,
            CalibratedRecordingFailureReason::ReopenRejected
        );
        assert!(harness.receiver.try_recv().is_err());
    }

    #[test]
    fn hot_pixel_calibrated_recording_without_verification_never_starts_recording() {
        let harness = CalibratedRecordingHarness::new();
        harness.start_without_verification("unverified-trial.mcap");
        next_hot_pixel_control(
            &harness.receiver,
            capture_protocol::wire::CommandKind::StartHotPixelBaseline,
        );
        harness.accept_completed_baseline();
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Apply)
        );
        next_configuration_control(&harness.receiver);
        harness.acknowledge_mask_apply();
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Reopen)
        );
        next_configuration_control(&harness.receiver);
        harness.acknowledge_reopen();
        let failure = match harness.supervisor.advance_calibrated_recording() {
            CalibratedRecordingAdvance::Failed(failure) => failure,
            other => panic!("expected a verification failure, got {other:?}"),
        };
        assert_eq!(failure.stage, CalibratedRecordingFailureStage::Verification);
        assert_eq!(
            failure.reason,
            CalibratedRecordingFailureReason::VerificationNotRequested
        );
        assert!(harness.receiver.try_recv().is_err());
    }

    #[test]
    fn hot_pixel_calibrated_recording_blocks_recording_when_the_active_mask_changes_after_verification()
     {
        let harness = CalibratedRecordingHarness::new();
        harness.start("changed-mask.mcap");
        next_hot_pixel_control(
            &harness.receiver,
            capture_protocol::wire::CommandKind::StartHotPixelBaseline,
        );
        harness.accept_completed_baseline();
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Apply)
        );
        next_configuration_control(&harness.receiver);
        harness.acknowledge_mask_apply();
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Reopen)
        );
        next_configuration_control(&harness.receiver);
        harness.acknowledge_reopen();
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Verification)
        );
        let verification_generation = next_hot_pixel_control(
            &harness.receiver,
            capture_protocol::wire::CommandKind::StartHotPixelBaseline,
        );
        harness.accept_report(verification_generation, &[]);
        let mut snapshot = harness.supervisor.snapshot();
        assert!(snapshot.hot_pixel_calibration.is_current());
        snapshot
            .acknowledged_configuration
            .as_mut()
            .unwrap()
            .pixel_mask = vec![0; native_stream_types::EVK4_HOT_PIXEL_PROFILE.mask.word_count];
        snapshot
            .configuration_state
            .as_mut()
            .unwrap()
            .applied
            .as_mut()
            .unwrap()
            .pixel_mask = vec![0; native_stream_types::EVK4_HOT_PIXEL_PROFILE.mask.word_count];
        *harness.supervisor.inner.lock().unwrap() = snapshot;
        let failure = match harness.supervisor.advance_calibrated_recording() {
            CalibratedRecordingAdvance::Failed(failure) => failure,
            other => panic!("expected a changed-mask failure, got {other:?}"),
        };
        assert_eq!(failure.stage, CalibratedRecordingFailureStage::Verification);
        assert_eq!(
            failure.reason,
            CalibratedRecordingFailureReason::VerificationNotCurrent
        );
        assert!(harness.receiver.try_recv().is_err());
    }

    #[test]
    fn hot_pixel_calibrated_recording_cancels_verification_when_the_session_changes() {
        let harness = CalibratedRecordingHarness::new();
        harness.start("verification-cancel.mcap");
        next_hot_pixel_control(
            &harness.receiver,
            capture_protocol::wire::CommandKind::StartHotPixelBaseline,
        );
        harness.accept_completed_baseline();
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Apply)
        );
        next_configuration_control(&harness.receiver);
        harness.acknowledge_mask_apply();
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Reopen)
        );
        next_configuration_control(&harness.receiver);
        harness.acknowledge_reopen();
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Transitioned(CalibratedRecordingStage::Verification)
        );
        next_hot_pixel_control(
            &harness.receiver,
            capture_protocol::wire::CommandKind::StartHotPixelBaseline,
        );
        let next_session = initial_state(53, RecordingPhase::Idle);
        assert!(
            harness
                .supervisor
                .accept_worker_configuration_state_for_test(next_session)
                .is_err()
        );
        let failure = match harness.supervisor.advance_calibrated_recording() {
            CalibratedRecordingAdvance::Failed(failure) => failure,
            other => panic!("expected a verification cancellation, got {other:?}"),
        };
        assert_eq!(failure.stage, CalibratedRecordingFailureStage::Verification);
        assert_eq!(
            failure.reason,
            CalibratedRecordingFailureReason::VerificationCancelled(
                HotPixelBaselineCancellationReason::SessionGenerationChanged
            )
        );
        assert!(harness.receiver.try_recv().is_err());
        assert!(
            !harness
                .supervisor
                .snapshot()
                .hot_pixel_calibration
                .is_current()
        );
    }

    #[test]
    fn hot_pixel_calibrated_recording_rejects_a_second_active_flow() {
        let harness = CalibratedRecordingHarness::new();
        harness.start("first-flow.mcap");
        let error = harness
            .supervisor
            .start_calibrated_recording(
                "second-flow.mcap".into(),
                50,
                HotPixelMaskSelection::Dominant,
                true,
                true,
            )
            .unwrap_err();
        assert!(error.contains("already active"), "{error}");
        next_hot_pixel_control(
            &harness.receiver,
            capture_protocol::wire::CommandKind::StartHotPixelBaseline,
        );
        assert!(harness.receiver.try_recv().is_err());
        assert_eq!(
            harness
                .supervisor
                .calibrated_recording()
                .plan()
                .unwrap()
                .destination,
            "first-flow.mcap"
        );
    }

    #[test]
    fn hot_pixel_calibrated_recording_operator_cancel_stops_the_baseline_and_never_records() {
        let harness = CalibratedRecordingHarness::new();
        harness.start("cancelled-by-operator.mcap");
        let baseline_generation = next_hot_pixel_control(
            &harness.receiver,
            capture_protocol::wire::CommandKind::StartHotPixelBaseline,
        );
        let cancellation = harness
            .supervisor
            .cancel_calibrated_recording(CalibratedRecordingCancellationReason::OperatorRequested)
            .expect("active flow cancellation");
        assert_eq!(
            cancellation.stage,
            CalibratedRecordingFailureStage::Baseline
        );
        assert_eq!(
            cancellation.reason,
            CalibratedRecordingCancellationReason::OperatorRequested
        );
        let stopped_generation = next_hot_pixel_control(
            &harness.receiver,
            capture_protocol::wire::CommandKind::StopHotPixelBaseline,
        );
        assert_eq!(stopped_generation, baseline_generation);
        assert!(harness.receiver.try_recv().is_err());
        let state = harness.supervisor.calibrated_recording();
        assert_eq!(state.stage(), CalibratedRecordingStage::Cancelled);
        assert_eq!(
            state.cancellation().unwrap().reason,
            CalibratedRecordingCancellationReason::OperatorRequested
        );
        assert_eq!(
            harness.supervisor.advance_calibrated_recording(),
            CalibratedRecordingAdvance::Cancelled(cancellation)
        );
        assert_eq!(
            harness
                .supervisor
                .snapshot()
                .hot_pixel
                .cancellation()
                .unwrap()
                .reason,
            HotPixelBaselineCancellationReason::CalibratedRecordingStopped
        );
    }

    #[test]
    fn hot_pixel_calibrated_recording_fails_before_recording_when_the_source_is_not_ready() {
        let harness = CalibratedRecordingHarness::new();
        harness.start("source-loss.mcap");
        let baseline_generation = next_hot_pixel_control(
            &harness.receiver,
            capture_protocol::wire::CommandKind::StartHotPixelBaseline,
        );
        harness.supervisor.inner.lock().unwrap().camera_ready = false;
        let failure = match harness.supervisor.advance_calibrated_recording() {
            CalibratedRecordingAdvance::Failed(failure) => failure,
            other => panic!("expected a source failure, got {other:?}"),
        };
        assert_eq!(failure.stage, CalibratedRecordingFailureStage::Baseline);
        assert_eq!(
            failure.reason,
            CalibratedRecordingFailureReason::SourceNotReady
        );
        assert_eq!(
            next_hot_pixel_control(
                &harness.receiver,
                capture_protocol::wire::CommandKind::StopHotPixelBaseline,
            ),
            baseline_generation
        );
        assert!(harness.receiver.try_recv().is_err());
    }

    #[test]
    fn supervisor_api_emits_typed_mask_and_absent_rate_limiter_request() {
        let supervisor = Supervisor::new();
        let state = initial_state(73, RecordingPhase::Idle);
        let capabilities = configuration::evk4_device_capabilities("fixture", None).unwrap();
        let (sender, receiver) = mpsc::sync_channel(8);
        *supervisor.control.lock().unwrap() = Some(sender);
        *supervisor.inner.lock().unwrap() = Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Camera),
            camera_ready: true,
            configuration_state: Some(state.clone()),
            device_capabilities: Some(capabilities),
            diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
            ..Snapshot::default()
        };
        let mut draft = state.clone();
        draft.requested.pixel_mask[0] = 1;
        draft.requested.rate_limiter = None;
        supervisor.submit_configuration_state(draft).unwrap();
        let Control::Configuration(packet, generation, request_id) = receiver.try_recv().unwrap()
        else {
            panic!("production supervisor did not enqueue a configuration envelope");
        };
        assert_eq!((generation, request_id), (73, 2));
        let decoded =
            configuration::decode_configuration_state(&packet, Some(73), Some(1), None).unwrap();
        assert_eq!(decoded.requested.pixel_mask[0], 1);
        assert_eq!(decoded.requested.rate_limiter, None);
        assert_eq!(decoded.current, None);
        assert_eq!(decoded.applied, None);
        assert_eq!(
            supervisor.snapshot().pending_configuration_request,
            Some((73, 2))
        );
    }

    #[test]
    fn display_request_encodes_acknowledged_camera_shadow_not_caller_fields() {
        let supervisor = Supervisor::new();
        let mut acknowledged_state = initial_state(77, RecordingPhase::Idle);
        let acknowledged = DeviceSensorConfiguration::default();
        acknowledged_state.current = Some(acknowledged.clone());
        acknowledged_state.current_origin = ValueOrigin::ApplicationShadow;
        acknowledged_state.applied = Some(acknowledged.clone());
        acknowledged_state.applied_origin = ValueOrigin::ApplicationShadow;
        acknowledged_state.apply_status = ApplyStatus::AppliedUnverified;
        acknowledged_state.readback_mode = ReadbackMode::ApplicationShadow;
        acknowledged_state.acknowledged_request_id = acknowledged_state.request_id;
        let (sender, receiver) = mpsc::sync_channel(8);
        *supervisor.control.lock().unwrap() = Some(sender);
        *supervisor.inner.lock().unwrap() = Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Camera),
            camera_ready: true,
            configuration_state: Some(acknowledged_state.clone()),
            ..Snapshot::default()
        };
        let mut request = acknowledged_state;
        request.visualization.display_mode = capture_protocol::wire::DisplayMode::Automatic;
        request.visualization.display_preset = capture_protocol::wire::DisplayPreset::Detail;
        request.visualization.accumulation_ms = 25;
        let mut forged_current = acknowledged.clone();
        forged_current.biases.pr = 901;
        let mut forged_applied = acknowledged.clone();
        forged_applied.biases.fo = -902;
        request.current = Some(forged_current);
        request.current_origin = ValueOrigin::DriverDefault;
        request.applied = Some(forged_applied);
        request.applied_origin = ValueOrigin::ApplicationRequest;
        request.readback_mode = ReadbackMode::Unavailable;
        supervisor.submit_configuration_state(request).unwrap();
        let Control::Configuration(packet, generation, request_id) = receiver.try_recv().unwrap()
        else {
            panic!("production supervisor did not enqueue the display request");
        };
        assert_eq!((generation, request_id), (77, 2));
        let decoded =
            configuration::decode_configuration_state(&packet, Some(77), Some(1), None).unwrap();
        assert_eq!(decoded.current, Some(acknowledged.clone()));
        assert_eq!(decoded.current_origin, ValueOrigin::ApplicationShadow);
        assert_eq!(decoded.applied, Some(acknowledged));
        assert_eq!(decoded.applied_origin, ValueOrigin::ApplicationShadow);
        assert_eq!(decoded.readback_mode, ReadbackMode::ApplicationShadow);
        assert_eq!(decoded.acknowledged_request_id, 0);
        assert_eq!(decoded.apply_status, ApplyStatus::Pending);
        assert_eq!(
            decoded.visualization.display_mode,
            capture_protocol::wire::DisplayMode::Automatic
        );
        assert_eq!(
            decoded.visualization.display_preset,
            capture_protocol::wire::DisplayPreset::Detail
        );
    }

    #[test]
    fn supervisor_rejects_configuration_for_non_camera_source_without_enqueue() {
        let supervisor = Supervisor::new();
        let state = initial_state(74, RecordingPhase::Idle);
        let (sender, receiver) = mpsc::sync_channel(8);
        *supervisor.control.lock().unwrap() = Some(sender);
        *supervisor.inner.lock().unwrap() = Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Synthetic),
            camera_ready: false,
            configuration_state: Some(state.clone()),
            ..Snapshot::default()
        };
        let mut request = state;
        request.requested.enable_output = false;
        assert!(
            supervisor
                .submit_configuration_state(request)
                .unwrap_err()
                .contains("physical camera controls require a ready, active camera")
        );
        assert!(receiver.try_recv().is_err());
        assert_eq!(supervisor.snapshot().pending_configuration_request, None);
    }

    #[test]
    fn supervisor_explicit_reopen_route_accepts_valid_open_time_draft_only() {
        let supervisor = Supervisor::new();
        let state = initial_state(78, RecordingPhase::Idle);
        let (sender, receiver) = mpsc::sync_channel(8);
        *supervisor.control.lock().unwrap() = Some(sender);
        *supervisor.inner.lock().unwrap() = Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Camera),
            camera_ready: true,
            diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
            device_capabilities: Some(
                configuration::evk4_device_capabilities("0.17.0", None).unwrap(),
            ),
            configuration_state: Some(state.clone()),
            ..Snapshot::default()
        };

        let mut draft = state;
        draft.requested.clock = capture_protocol::wire::ClockValue::External;
        draft.requested.enable_external_trigger = false;
        draft.requested.rate_limiter = Some(configuration::RateLimiter {
            reference_period_us: 31,
            maximum_events_per_period: 4_000_000,
        });

        assert!(
            supervisor
                .submit_configuration_state(draft.clone())
                .is_err()
        );
        assert!(receiver.try_recv().is_err());
        supervisor.submit_camera_reopen_state(draft).unwrap();
        let Control::Configuration(packet, generation, request_id) = receiver.try_recv().unwrap()
        else {
            panic!("production supervisor did not enqueue the reopen request");
        };
        assert_eq!((generation, request_id), (78, 2));
        let decoded = configuration::decode_camera_reconnect_request(&packet).unwrap();
        assert_eq!(
            decoded.requested.clock,
            capture_protocol::wire::ClockValue::External
        );
        assert!(!decoded.requested.enable_external_trigger);
        assert_eq!(
            decoded.requested.rate_limiter,
            Some(configuration::RateLimiter {
                reference_period_us: 31,
                maximum_events_per_period: 4_000_000,
            })
        );
    }

    #[test]
    fn supervisor_admits_only_native_threshold_wire_representation_through_the_live_queue() {
        let supervisor = Supervisor::new();
        let state = initial_state(81, RecordingPhase::Idle);
        let (sender, receiver) = mpsc::sync_channel(8);
        *supervisor.control.lock().unwrap() = Some(sender);
        let legacy_capabilities = configuration::evk4_device_capabilities("0.18.2", None).unwrap();
        let legacy_threshold = legacy_capabilities
            .attributes
            .iter()
            .find(|attribute| attribute.id == capture_protocol::wire::AttributeId::BiasDiffOn)
            .unwrap();
        assert_eq!(
            legacy_capabilities.model,
            capture_protocol::wire::DeviceModel::PropheseeEvk4
        );
        assert_eq!(legacy_capabilities.driver_name, "neuromorphic_drivers");
        assert_eq!(legacy_capabilities.driver_version, "0.18.2");
        assert_eq!(
            legacy_threshold.bounds.knowledge,
            capture_protocol::wire::ConstraintKnowledge::Unknown
        );
        assert_eq!(
            legacy_threshold.bounds.provenance,
            capture_protocol::wire::ConstraintProvenance::Unknown
        );
        assert!(legacy_threshold.bounds.minimum.is_none());
        assert!(legacy_threshold.bounds.maximum.is_none());
        *supervisor.inner.lock().unwrap() = Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Camera),
            camera_ready: true,
            diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
            device_capabilities: Some(legacy_capabilities),
            configuration_state: Some(state.clone()),
            ..Snapshot::default()
        };
        let mut requested = state.clone();
        requested.requested.biases.diff_on = 1;
        let error = supervisor
            .submit_configuration_state(requested)
            .unwrap_err();
        assert!(
            error.contains("device-reported safe bounds are unavailable for BiasDiffOn"),
            "{error}"
        );
        assert!(receiver.try_recv().is_err());

        let native_capabilities = configuration::evk4_device_capabilities("0.17.0", None).unwrap();
        let native_threshold = native_capabilities
            .attributes
            .iter()
            .find(|attribute| attribute.id == capture_protocol::wire::AttributeId::BiasDiffOff)
            .unwrap();
        assert_eq!(
            native_capabilities.model,
            capture_protocol::wire::DeviceModel::PropheseeEvk4
        );
        assert_eq!(native_capabilities.driver_name, "neuromorphic_drivers");
        assert_eq!(native_capabilities.driver_version, "0.17.0");
        assert_eq!(
            native_threshold.bounds.provenance,
            capture_protocol::wire::ConstraintProvenance::WireType
        );
        assert_eq!(
            native_threshold.bounds.minimum,
            Some(configuration::CapabilityValue::Int16(0))
        );
        assert_eq!(
            native_threshold.bounds.maximum,
            Some(configuration::CapabilityValue::Int16(i16::from(u8::MAX)))
        );
        *supervisor.inner.lock().unwrap() = Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Camera),
            camera_ready: true,
            diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
            device_capabilities: Some(native_capabilities),
            configuration_state: Some(state.clone()),
            ..Snapshot::default()
        };
        let mut requested = state.clone();
        requested.requested.biases.diff_off = i16::from(u8::MAX);
        supervisor
            .submit_configuration_state(requested.clone())
            .unwrap();
        let Control::Configuration(packet, generation, request_id) = receiver.try_recv().unwrap()
        else {
            panic!("production supervisor did not enqueue a live threshold request");
        };
        assert_eq!((generation, request_id), (81, 2));
        let decoded =
            configuration::decode_configuration_state(&packet, Some(81), Some(1), None).unwrap();
        assert_eq!(decoded.requested.biases.diff_on, 0);
        assert_eq!(decoded.requested.biases.diff_off, i16::from(u8::MAX));
        assert_eq!(decoded.apply_status, ApplyStatus::Pending);
        assert_eq!(decoded.applied, state.applied);
        assert_eq!(decoded.readback_mode, ReadbackMode::Unavailable);
    }

    #[test]
    fn supervisor_rejects_reopen_during_recording_and_stale_generation() {
        let supervisor = Supervisor::new();
        let state = initial_state(78, RecordingPhase::Recording);
        let (sender, receiver) = mpsc::sync_channel(8);
        *supervisor.control.lock().unwrap() = Some(sender);
        *supervisor.inner.lock().unwrap() = Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Camera),
            camera_ready: true,
            diagnostics: Some(diagnostics_with_recording_phase(Some(
                RecordingPhase::Recording,
            ))),
            device_capabilities: Some(
                configuration::evk4_device_capabilities("0.17.0", None).unwrap(),
            ),
            configuration_state: Some(state.clone()),
            ..Snapshot::default()
        };
        assert!(
            supervisor
                .submit_camera_reopen_state(state.clone())
                .is_err()
        );
        assert!(receiver.try_recv().is_err());
        let mut draft = state;
        draft.requested.clock = capture_protocol::wire::ClockValue::External;
        assert!(
            supervisor
                .submit_camera_reopen_state(draft.clone())
                .is_err()
        );
        assert!(receiver.try_recv().is_err());

        let mut stale = draft;
        stale.session_generation = 77;
        assert!(supervisor.submit_camera_reopen_state(stale).is_err());
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn supervisor_accepts_only_matching_fresh_generation_after_reopen() {
        let requested = DeviceSensorConfiguration {
            clock: capture_protocol::wire::ClockValue::External,
            enable_external_trigger: false,
            rate_limiter: Some(configuration::RateLimiter {
                reference_period_us: 31,
                maximum_events_per_period: 4_000_000,
            }),
            ..DeviceSensorConfiguration::default()
        };
        let mut pending = initial_state(78, RecordingPhase::Idle);
        pending.request_id = 3;
        pending.acknowledged_request_id = 2;
        pending.requested = requested.clone();
        pending.apply_status = ApplyStatus::Pending;
        let mut snapshot = Snapshot {
            configuration_state: Some(pending),
            pending_configuration_request: Some((78, 3)),
            pending_camera_reopen: true,
            session_errors: vec![SessionDiagnostic::from_worker(
                "camera_unavailable",
                "previous camera generation failed",
            )],
            stderr: "previous generation log".into(),
            ..Snapshot::default()
        };
        let mut reopened = initial_state(79, RecordingPhase::Idle);
        reopened.requested = requested.clone();
        reopened.current = Some(requested.clone());
        reopened.current_origin = ValueOrigin::ApplicationShadow;
        reopened.applied = Some(requested.clone());
        reopened.applied_origin = ValueOrigin::ApplicationShadow;
        reopened.apply_status = ApplyStatus::AppliedUnverified;
        reopened.request_id = 1;
        reopened.acknowledged_request_id = 1;

        let mut stale_acknowledgement = reopened.clone();
        stale_acknowledgement.acknowledged_request_id = 2;
        assert!(accept_configuration_state(&mut snapshot, stale_acknowledgement).is_err());
        assert_eq!(snapshot.pending_configuration_request, Some((78, 3)));
        assert!(snapshot.pending_camera_reopen);

        accept_configuration_state(&mut snapshot, reopened.clone()).unwrap();

        assert_eq!(snapshot.configuration_state, Some(reopened));
        assert_eq!(snapshot.pending_configuration_request, None);
        assert!(!snapshot.pending_camera_reopen);
        assert_eq!(snapshot.acknowledged_configuration, Some(requested));
        assert!(snapshot.session_errors.is_empty());
        assert!(snapshot.stderr.is_empty());
    }

    #[test]
    fn supervisor_retries_failed_sensor_requests_against_the_acknowledged_configuration() {
        for apply_status in [ApplyStatus::Rejected, ApplyStatus::Failed] {
            let acknowledged = DeviceSensorConfiguration::default();
            let mut failed = initial_state(82, RecordingPhase::Idle);
            failed.request_id = 2;
            failed.acknowledged_request_id = 1;
            failed.requested.enable_output = false;
            failed.current = Some(acknowledged.clone());
            failed.current_origin = ValueOrigin::ApplicationShadow;
            failed.applied = Some(acknowledged.clone());
            failed.applied_origin = ValueOrigin::ApplicationShadow;
            failed.apply_status = apply_status;
            failed.error = Some(format!("{apply_status:?} from the backend"));
            let capabilities = configuration::evk4_device_capabilities("0.17.0", None).unwrap();

            let locked = Supervisor::new();
            let (locked_sender, locked_receiver) = mpsc::sync_channel(8);
            *locked.control.lock().unwrap() = Some(locked_sender);
            *locked.inner.lock().unwrap() = Snapshot {
                phase: Phase::Running,
                source: Some(capture_protocol::Source::Camera),
                camera_ready: true,
                diagnostics: Some(diagnostics_with_recording_phase(Some(
                    RecordingPhase::Recording,
                ))),
                device_capabilities: Some(capabilities.clone()),
                configuration_state: Some(failed.clone()),
                acknowledged_configuration: Some(acknowledged.clone()),
                ..Snapshot::default()
            };
            let error = locked
                .submit_configuration_state(failed.clone())
                .unwrap_err();
            assert!(error.contains("locked during recording"), "{error}");
            assert!(locked_receiver.try_recv().is_err());
            assert_eq!(locked.snapshot().pending_configuration_request, None);

            let supervisor = Supervisor::new();
            let (sender, receiver) = mpsc::sync_channel(8);
            *supervisor.control.lock().unwrap() = Some(sender);
            *supervisor.inner.lock().unwrap() = Snapshot {
                phase: Phase::Running,
                source: Some(capture_protocol::Source::Camera),
                camera_ready: true,
                diagnostics: Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle))),
                device_capabilities: Some(capabilities),
                configuration_state: Some(failed.clone()),
                acknowledged_configuration: Some(acknowledged.clone()),
                ..Snapshot::default()
            };

            supervisor
                .submit_configuration_state(failed.clone())
                .unwrap();
            let Control::Configuration(packet, generation, request_id) =
                receiver.try_recv().unwrap()
            else {
                panic!("matching failed request was not re-enqueued by the production supervisor");
            };
            assert_eq!((generation, request_id), (82, 3));
            let decoded =
                configuration::decode_configuration_state(&packet, Some(82), Some(2), None)
                    .unwrap();
            assert_eq!(decoded.requested, failed.requested);
            assert_eq!(decoded.apply_status, ApplyStatus::Pending);
            assert_eq!(decoded.acknowledged_request_id, 0);
            assert_eq!(decoded.current, Some(acknowledged.clone()));
            assert_eq!(decoded.applied, Some(acknowledged.clone()));

            let accepted = supervisor.snapshot();
            assert_eq!(accepted.pending_configuration_request, Some((82, 3)));
            assert_eq!(
                accepted.acknowledged_configuration,
                Some(acknowledged.clone())
            );
            assert_eq!(
                accepted
                    .configuration_state
                    .as_ref()
                    .unwrap()
                    .acknowledged_request_id,
                1
            );
            assert_eq!(
                accepted.configuration_state.as_ref().unwrap().applied,
                Some(acknowledged.clone())
            );
        }
    }

    #[test]
    fn supervisor_does_not_accept_unrequested_or_mismatched_new_generation() {
        let mut pending = initial_state(78, RecordingPhase::Idle);
        pending.request_id = 2;
        pending.requested.clock = capture_protocol::wire::ClockValue::External;
        pending.apply_status = ApplyStatus::Pending;
        let mut snapshot = Snapshot {
            configuration_state: Some(pending),
            pending_configuration_request: Some((78, 2)),
            pending_camera_reopen: true,
            ..Snapshot::default()
        };
        let mut unexpected = initial_state(79, RecordingPhase::Idle);
        unexpected.current = Some(DeviceSensorConfiguration::default());
        unexpected.current_origin = ValueOrigin::ApplicationShadow;
        unexpected.applied = Some(DeviceSensorConfiguration::default());
        unexpected.applied_origin = ValueOrigin::ApplicationShadow;
        unexpected.apply_status = ApplyStatus::AppliedUnverified;
        unexpected.acknowledged_request_id = 1;

        assert!(accept_configuration_state(&mut snapshot, unexpected).is_err());
        assert_eq!(snapshot.pending_configuration_request, Some((78, 2)));
        assert!(snapshot.pending_camera_reopen);
    }

    #[test]
    fn supervisor_admits_display_only_request_during_synthetic_recording() {
        let supervisor = Supervisor::new();
        let state = initial_state(78, RecordingPhase::Recording);
        let (sender, receiver) = mpsc::sync_channel(8);
        *supervisor.control.lock().unwrap() = Some(sender);
        *supervisor.inner.lock().unwrap() = Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Synthetic),
            camera_ready: false,
            configuration_state: Some(state.clone()),
            ..Snapshot::default()
        };
        let mut request = state;
        request.visualization.display_mode = capture_protocol::wire::DisplayMode::Automatic;
        request.visualization.display_preset = capture_protocol::wire::DisplayPreset::Context;
        supervisor.submit_configuration_state(request).unwrap();
        let Control::Configuration(packet, generation, request_id) = receiver.try_recv().unwrap()
        else {
            panic!("production supervisor did not enqueue synthetic display settings");
        };
        assert_eq!((generation, request_id), (78, 2));
        let decoded =
            configuration::decode_configuration_state(&packet, Some(78), Some(1), None).unwrap();
        assert_eq!(decoded.requested, DeviceSensorConfiguration::default());
        assert_eq!(decoded.recording.phase, RecordingPhase::Recording);
        assert_eq!(
            decoded.visualization.display_mode,
            capture_protocol::wire::DisplayMode::Automatic
        );
        assert_eq!(
            decoded.visualization.display_preset,
            capture_protocol::wire::DisplayPreset::Context
        );
        assert_eq!(
            supervisor.snapshot().pending_configuration_request,
            Some((78, 2))
        );
    }

    #[test]
    fn unknown_reported_bias_bounds_reject_only_changed_biases() {
        let before = DeviceSensorConfiguration::default();
        let mut after = before.clone();
        after.x_mask[0] = 1;
        let unknown = configuration::evk4_device_capabilities("fixture", None).unwrap();
        assert!(validate_live_sensor_changes(&before, &after, Some(&unknown)).is_ok());
        after.biases.fo = 1;
        assert!(
            validate_live_sensor_changes(&before, &after, Some(&unknown))
                .unwrap_err()
                .contains("bounds are unavailable")
        );
        let mut bounds = std::collections::BTreeMap::new();
        bounds.insert("fo", (0, 2));
        let known = configuration::evk4_device_capabilities("fixture", Some(&bounds)).unwrap();
        assert!(validate_live_sensor_changes(&before, &after, Some(&known)).is_ok());
        after.biases.fo = 3;
        assert!(validate_live_sensor_changes(&before, &after, Some(&known)).is_err());
    }

    #[test]
    fn stale_or_replayed_diagnostics_never_replace_the_reader_state() {
        let mut reader = ReaderState::default();
        let mut current = diagnostics_with_recording_phase(Some(RecordingPhase::Recording));
        current.session_generation = 73;
        current.diagnostic_sequence = 9;
        assert!(accept_worker_diagnostics(&mut reader, current));
        let accepted = reader.diagnostics.clone().expect("accepted diagnostics");

        let mut older_generation = diagnostics_with_recording_phase(Some(RecordingPhase::Idle));
        older_generation.session_generation = 72;
        older_generation.diagnostic_sequence = 10;
        assert!(!accept_worker_diagnostics(&mut reader, older_generation));
        assert_eq!(reader.diagnostics.as_ref(), Some(&accepted));

        let mut replayed_sequence = diagnostics_with_recording_phase(Some(RecordingPhase::Idle));
        replayed_sequence.session_generation = 73;
        replayed_sequence.diagnostic_sequence = 9;
        assert!(!accept_worker_diagnostics(&mut reader, replayed_sequence));
        assert_eq!(reader.diagnostics.as_ref(), Some(&accepted));

        let mut newer = diagnostics_with_recording_phase(Some(RecordingPhase::Flushing));
        newer.session_generation = 73;
        newer.diagnostic_sequence = 10;
        assert!(accept_worker_diagnostics(&mut reader, newer));
        assert_eq!(
            reader
                .diagnostics
                .as_ref()
                .and_then(|value| value.recording.phase),
            Some(RecordingPhase::Flushing)
        );
    }

    #[test]
    fn reader_accepts_retry_after_rejected_start_but_not_after_incomplete_failure() {
        let mut reader = ReaderState::default();
        let mut rejected = diagnostics_with_recording_phase(Some(RecordingPhase::Failed));
        rejected.session_generation = 73;
        rejected.diagnostic_sequence = 1;
        rejected.recording.outcome = capture_protocol::wire::RecordingOutcome::Rejected;
        assert!(accept_worker_diagnostics(&mut reader, rejected));

        let mut restarted = diagnostics_with_recording_phase(Some(RecordingPhase::Starting));
        restarted.session_generation = 73;
        restarted.diagnostic_sequence = 2;
        assert!(accept_worker_diagnostics(&mut reader, restarted));
        assert_eq!(
            reader
                .diagnostics
                .as_ref()
                .and_then(|value| value.recording.phase),
            Some(RecordingPhase::Starting)
        );

        let mut incomplete = diagnostics_with_recording_phase(Some(RecordingPhase::Failed));
        incomplete.session_generation = 73;
        incomplete.diagnostic_sequence = 3;
        incomplete.recording.outcome = capture_protocol::wire::RecordingOutcome::FailedIncomplete;
        assert!(accept_worker_diagnostics(&mut reader, incomplete));
        let mut later_idle = diagnostics_with_recording_phase(Some(RecordingPhase::Idle));
        later_idle.session_generation = 73;
        later_idle.diagnostic_sequence = 4;
        assert!(!accept_worker_diagnostics(&mut reader, later_idle));
        assert_eq!(
            reader
                .diagnostics
                .as_ref()
                .and_then(|value| value.recording.phase),
            Some(RecordingPhase::Failed)
        );
    }

    #[test]
    fn rejected_start_unlocks_recording_but_incomplete_failure_keeps_it_locked() {
        let mut snapshot = Snapshot {
            phase: Phase::Running,
            source: Some(capture_protocol::Source::Synthetic),
            diagnostics: Some(diagnostics_with_recording_phase(Some(
                RecordingPhase::Failed,
            ))),
            recording_context_locked: true,
            ..Snapshot::default()
        };
        {
            let recording = &mut snapshot.diagnostics.as_mut().unwrap().recording;
            recording.outcome = capture_protocol::wire::RecordingOutcome::Rejected;
            recording.path = Some("/scratch/rejected.mcap".into());
        }
        snapshot.recorded_context_path = Some("/scratch/rejected.mcap".into());
        let recording = snapshot.diagnostics.as_ref().unwrap().recording.clone();
        reconcile_recording_context(&mut snapshot, &recording);
        assert!(!snapshot.recording_context_locked);
        assert!(!recording_locked(&snapshot));

        snapshot.recording_context_locked = true;
        {
            let recording = &mut snapshot.diagnostics.as_mut().unwrap().recording;
            recording.outcome = capture_protocol::wire::RecordingOutcome::FailedIncomplete;
        }
        let recording = snapshot.diagnostics.as_ref().unwrap().recording.clone();
        reconcile_recording_context(&mut snapshot, &recording);
        assert!(snapshot.recording_context_locked);
        assert!(recording_locked(&snapshot));
    }

    #[test]
    fn live_recording_diagnostics_override_idle_embedded_recording_phase() {
        let snapshot = Snapshot {
            configuration_state: Some(initial_state(73, RecordingPhase::Idle)),
            diagnostics: Some(diagnostics_with_recording_phase(Some(
                RecordingPhase::Recording,
            ))),
            ..Default::default()
        };
        assert!(recording_locked(&snapshot));
    }

    #[test]
    fn recording_lock_fails_closed_without_diagnostics_or_known_recording_phase() {
        let mut snapshot = Snapshot {
            configuration_state: Some(initial_state(73, RecordingPhase::Idle)),
            ..Default::default()
        };
        assert!(recording_locked(&snapshot));
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(None));
        assert!(recording_locked(&snapshot));
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(RecordingPhase::Idle)));
        assert!(!recording_locked(&snapshot));
        snapshot.diagnostics = Some(diagnostics_with_recording_phase(Some(
            RecordingPhase::Completed,
        )));
        assert!(!recording_locked(&snapshot));
    }

    #[test]
    fn driver_call_returned_releases_lifecycle_without_advancing_acknowledged_shadow() {
        let mut snapshot = Snapshot {
            configuration_state: Some(initial_state(73, RecordingPhase::Idle)),
            ..Default::default()
        };
        let mut latest = initial_state(73, RecordingPhase::Idle);
        latest.request_id = 2;
        latest.apply_status = ApplyStatus::Pending;
        snapshot.configuration_state = Some(latest.clone());
        snapshot.pending_configuration_request = Some((73, 2));
        let stale = initial_state(73, RecordingPhase::Idle);
        assert!(accept_configuration_state(&mut snapshot, stale).is_err());
        assert_eq!(snapshot.pending_configuration_request, Some((73, 2)));
        assert_eq!(snapshot.configuration_state.as_ref().unwrap().request_id, 2);

        let mut returned = latest.clone();
        returned.apply_status = ApplyStatus::DriverCallReturned;
        accept_configuration_state(&mut snapshot, returned.clone()).unwrap();
        assert_eq!(snapshot.pending_configuration_request, None);
        assert_eq!(snapshot.configuration_state, Some(returned));
        assert_eq!(
            snapshot
                .configuration_state
                .as_ref()
                .unwrap()
                .acknowledged_request_id,
            0
        );
        assert!(snapshot.acknowledged_configuration.is_none());

        let mut shadow_changed = latest;
        shadow_changed.apply_status = ApplyStatus::DriverCallReturned;
        shadow_changed.current = Some(DeviceSensorConfiguration::default());
        let mut snapshot = Snapshot {
            pending_configuration_request: Some((73, 2)),
            ..Default::default()
        };
        let mut latest = initial_state(73, RecordingPhase::Idle);
        latest.request_id = 2;
        latest.apply_status = ApplyStatus::Pending;
        snapshot.configuration_state = Some(latest);
        assert!(accept_configuration_state(&mut snapshot, shadow_changed).is_err());
        assert_eq!(snapshot.pending_configuration_request, Some((73, 2)));
    }

    struct ScriptedInstrumentLink {
        responses: std::collections::BTreeMap<String, VecDeque<String>>,
        last_values: std::collections::BTreeMap<String, String>,
    }

    impl ScriptedInstrumentLink {
        fn new(entries: Vec<(&str, Vec<&str>)>) -> Self {
            let mut responses: std::collections::BTreeMap<String, VecDeque<String>> =
                std::collections::BTreeMap::new();
            for (query, values) in entries {
                responses.insert(
                    query.to_string(),
                    values.iter().map(|value| value.to_string()).collect(),
                );
            }
            Self {
                responses,
                last_values: std::collections::BTreeMap::new(),
            }
        }
    }

    impl native_instruments::InstrumentLink for ScriptedInstrumentLink {
        fn query(&mut self, command: &str) -> Result<String, native_instruments::InstrumentError> {
            if let Some(queue) = self.responses.get_mut(command)
                && let Some(value) = queue.pop_front()
            {
                self.last_values.insert(command.to_string(), value.clone());
                return Ok(value);
            }
            self.last_values.get(command).cloned().ok_or_else(|| {
                native_instruments::InstrumentError::BulkIn {
                    context: "fake instrument link query failed".to_owned(),
                    source: format!("no scripted response for {command}"),
                }
            })
        }

        fn write(&mut self, _command: &str) -> Result<(), native_instruments::InstrumentError> {
            Ok(())
        }
    }

    fn scripted_wavegen_link() -> ScriptedInstrumentLink {
        ScriptedInstrumentLink::new(vec![
            ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
            ("FUNCtion?", vec!["SINusoid", "SINusoid"]),
            ("FREQuency?", vec!["0.5", "0.5"]),
            ("VOLTage?", vec!["0.36", "0.36"]),
            ("VOLTage:OFFSet?", vec!["0.18", "0.18"]),
            ("PHASe?", vec!["0", "0"]),
            ("OUTPut?", vec!["0", "0"]),
            ("OUTPut:SYNC?", vec!["1", "1"]),
            ("DISPlay?", vec!["1", "0", "0", "1", "1", "0"]),
            ("SYSTem:ERRor?", vec!["+0,No error", "+0,No error"]),
        ])
    }

    fn scripted_scope_link() -> ScriptedInstrumentLink {
        ScriptedInstrumentLink::new(vec![
            (
                "*IDN?",
                vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"],
            ),
            (":CHANnel4:DISPlay?", vec!["1", "0", "0", "1", "1", "0"]),
            (":CHANnel4:SCALe?", vec!["0.2", "0.2"]),
            (":CHANnel4:COUPling?", vec!["DC", "DC"]),
            (":TIMebase:SCALe?", vec!["0.5", "0.5"]),
            (
                ":DISPlay:INTensity:WAVeform?",
                vec!["75", "0", "0", "75", "75", "0"],
            ),
            (":DISPlay:LABel?", vec!["1", "0", "0", "1", "1", "0"]),
        ])
    }

    #[test]
    fn recording_is_blocked_until_bench_displays_verify() {
        let harness = CalibratedRecordingHarness::new();
        let (instruments, updates) =
            native_instruments::BenchInstruments::start_with_links(None, None);
        harness
            .supervisor
            .install_test_bench_instruments(instruments, updates);
        let error = harness
            .supervisor
            .start_recording("dark-gate.mcap".to_owned(), 50)
            .expect_err("unreachable bench instruments must block recording");
        assert!(
            error.contains("Recording blocked: bench displays not verified"),
            "{error}"
        );
        assert!(harness.receiver.try_recv().is_err());
    }

    #[test]
    fn recording_starts_once_bench_displays_verify_dark_and_blanked() {
        let harness = CalibratedRecordingHarness::new();
        let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
            Some(Box::new(scripted_wavegen_link())),
            Some(Box::new(scripted_scope_link())),
        );
        harness
            .supervisor
            .install_test_bench_instruments(instruments, updates);
        wait_for_bench_state(
            &harness.supervisor,
            native_instruments::InstrumentDisplayState::DarkConfirmed,
            native_instruments::InstrumentDisplayState::BlankedConfirmed,
        );
        harness
            .supervisor
            .start_recording("dark-verified.mcap".to_owned(), 50)
            .expect("verified bench displays must admit recording");
        assert!(matches!(
            harness.receiver.try_recv(),
            Ok(Control::StartRecording(_))
        ));
    }

    fn wait_for_bench_state(
        supervisor: &Supervisor,
        wavegen: native_instruments::InstrumentDisplayState,
        scope: native_instruments::InstrumentDisplayState,
    ) {
        loop {
            let bench = {
                let lifecycle = supervisor
                    .bench_lifecycle
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match &*lifecycle {
                    BenchLifecycle::Active { handle, .. } => handle.state(),
                    _ => native_instruments::BenchInstrumentsUpdate::default(),
                }
            };
            if bench.wavegen_display == wavegen && bench.scope_display == scope {
                return;
            }
            if matches!(
                bench.wavegen_display,
                native_instruments::InstrumentDisplayState::Failed { .. }
            ) || matches!(
                bench.scope_display,
                native_instruments::InstrumentDisplayState::Failed { .. }
            ) {
                panic!(
                    "bench instrument failed while waiting for {wavegen:?}/{scope:?}: {bench:?}"
                );
            }
            let mut receiver = supervisor
                .bench_updates
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let receiver = receiver
                .as_mut()
                .expect("test bench updates receiver installed");
            receiver.recv().expect("bench update event must arrive");
        }
    }

    #[test]
    fn finishing_recording_restores_bench_displays() {
        let harness = CalibratedRecordingHarness::new();
        let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
            Some(Box::new(scripted_wavegen_link())),
            Some(Box::new(scripted_scope_link())),
        );
        harness
            .supervisor
            .install_test_bench_instruments(instruments, updates);
        wait_for_bench_state(
            &harness.supervisor,
            native_instruments::InstrumentDisplayState::DarkConfirmed,
            native_instruments::InstrumentDisplayState::BlankedConfirmed,
        );
        harness
            .supervisor
            .start_recording("restore-after.mcap".to_owned(), 50)
            .expect("verified bench displays must admit recording");
        assert!(matches!(
            harness.receiver.try_recv(),
            Ok(Control::StartRecording(_))
        ));
        harness.supervisor.restore_bench_displays_after_recording();
        wait_for_bench_state(
            &harness.supervisor,
            native_instruments::InstrumentDisplayState::Unknown,
            native_instruments::InstrumentDisplayState::Unknown,
        );
    }

    #[test]
    fn recording_attempt_after_restore_redarkens_and_blocks_until_verified() {
        let harness = CalibratedRecordingHarness::new();
        let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
            Some(Box::new(scripted_wavegen_link())),
            Some(Box::new(scripted_scope_link())),
        );
        harness
            .supervisor
            .install_test_bench_instruments(instruments, updates);
        wait_for_bench_state(
            &harness.supervisor,
            native_instruments::InstrumentDisplayState::DarkConfirmed,
            native_instruments::InstrumentDisplayState::BlankedConfirmed,
        );
        harness.supervisor.restore_bench_displays_after_recording();
        wait_for_bench_state(
            &harness.supervisor,
            native_instruments::InstrumentDisplayState::Unknown,
            native_instruments::InstrumentDisplayState::Unknown,
        );
        let blocked = harness
            .supervisor
            .start_recording("redarken.mcap".to_owned(), 50)
            .expect_err("restored displays must block until re-verified");
        assert!(
            blocked.contains("Recording blocked: bench displays not verified"),
            "{blocked}"
        );
        wait_for_bench_state(
            &harness.supervisor,
            native_instruments::InstrumentDisplayState::DarkConfirmed,
            native_instruments::InstrumentDisplayState::BlankedConfirmed,
        );
        harness
            .supervisor
            .start_recording("redarken.mcap".to_owned(), 50)
            .expect("re-darkened bench displays must admit recording");
        assert!(matches!(
            harness.receiver.try_recv(),
            Ok(Control::StartRecording(_))
        ));
    }

    fn scripted_wavegen_link_failing_first_off_then_succeeding() -> ScriptedInstrumentLink {
        ScriptedInstrumentLink::new(vec![
            ("*IDN?", vec!["Keysight Technologies,33521A,MY50002254,1.0"]),
            (
                "FUNCtion?",
                vec!["SINusoid", "SINusoid", "SINusoid", "SINusoid"],
            ),
            ("FREQuency?", vec!["0.5", "0.5", "0.5", "0.5"]),
            ("VOLTage?", vec!["0.36", "0.36", "0.36", "0.36"]),
            ("VOLTage:OFFSet?", vec!["0.18", "0.18", "0.18", "0.18"]),
            ("PHASe?", vec!["0", "0", "0", "0"]),
            ("OUTPut?", vec!["0", "1", "1", "1"]),
            ("OUTPut:SYNC?", vec!["1", "1", "1", "1"]),
            ("DISPlay?", vec!["1", "0", "0", "0"]),
            (
                "SYSTem:ERRor?",
                vec!["+0,No error", "+0,No error", "+0,No error", "+0,No error"],
            ),
        ])
    }

    fn scripted_scope_link_failing_first_off_then_succeeding() -> ScriptedInstrumentLink {
        ScriptedInstrumentLink::new(vec![
            (
                "*IDN?",
                vec!["Keysight Technologies,DSO-X 2024A,MY51290250,1.0"],
            ),
            (":CHANnel4:DISPlay?", vec!["1", "0", "0", "0"]),
            (":CHANnel4:SCALe?", vec!["0.2", "0.5", "0.5", "0.5"]),
            (":CHANnel4:COUPling?", vec!["DC", "DC", "DC", "DC"]),
            (":TIMebase:SCALe?", vec!["0.5", "0.5", "0.5", "0.5"]),
            (":DISPlay:INTensity:WAVeform?", vec!["75", "0", "0", "0"]),
            (":DISPlay:LABel?", vec!["1", "0", "0", "0"]),
        ])
    }

    fn wait_for_bench_failed(supervisor: &Supervisor) {
        loop {
            let bench = {
                let lifecycle = supervisor
                    .bench_lifecycle
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match &*lifecycle {
                    BenchLifecycle::Active { handle, .. } => handle.state(),
                    _ => native_instruments::BenchInstrumentsUpdate::default(),
                }
            };
            if matches!(
                bench.wavegen_display,
                native_instruments::InstrumentDisplayState::Failed { .. }
            ) && matches!(
                bench.scope_display,
                native_instruments::InstrumentDisplayState::Failed { .. }
            ) {
                return;
            }
            let mut receiver = supervisor
                .bench_updates
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let receiver = receiver
                .as_mut()
                .expect("test bench updates receiver installed");
            receiver.recv().expect("bench update event must arrive");
        }
    }

    fn wait_for_bench_darkened(supervisor: &Supervisor) {
        loop {
            let bench = {
                let lifecycle = supervisor
                    .bench_lifecycle
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match &*lifecycle {
                    BenchLifecycle::Active { handle, .. } => handle.state(),
                    _ => native_instruments::BenchInstrumentsUpdate::default(),
                }
            };
            if bench.wavegen_display == native_instruments::InstrumentDisplayState::DarkConfirmed
                && bench.scope_display
                    == native_instruments::InstrumentDisplayState::BlankedConfirmed
            {
                return;
            }
            let mut receiver = supervisor
                .bench_updates
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let receiver = receiver
                .as_mut()
                .expect("test bench updates receiver installed");
            receiver.recv().expect("bench update event must arrive");
        }
    }

    #[test]
    fn bench_state_surfaces_start_failure_instead_of_unknown() {
        let supervisor = Supervisor::new();
        *supervisor
            .bench_lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = BenchLifecycle::Failed {
            message: "bench instruments start thread could not be started".to_owned(),
            desired: BenchDesired::On,
            persisted: PersistedCapture::Empty,
        };
        let state = supervisor.bench_state();
        match state.wavegen_display {
            native_instruments::InstrumentDisplayState::Failed { message } => {
                assert!(message.contains("start thread"), "{message}");
            }
            other => panic!("expected wavegen Failed, got {other:?}"),
        }
        match state.scope_display {
            native_instruments::InstrumentDisplayState::Failed { message } => {
                assert!(message.contains("start thread"), "{message}");
            }
            other => panic!("expected scope Failed, got {other:?}"),
        }
    }

    #[test]
    fn bench_state_reports_starting_instead_of_unknown_when_required_without_handle() {
        let supervisor = Supervisor::new();
        *supervisor
            .bench_lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = BenchLifecycle::Starting {
            desired: BenchDesired::On,
            persisted: PersistedCapture::Empty,
        };
        let state = supervisor.bench_state();
        match state.wavegen_display {
            native_instruments::InstrumentDisplayState::Failed { message } => {
                assert!(message.contains("starting"), "{message}");
            }
            other => panic!("expected wavegen Failed, got {other:?}"),
        }
        match state.scope_display {
            native_instruments::InstrumentDisplayState::Failed { message } => {
                assert!(message.contains("starting"), "{message}");
            }
            other => panic!("expected scope Failed, got {other:?}"),
        }
    }

    #[test]
    fn bench_sync_requeues_displays_off_after_failed_attempt() {
        let harness = CalibratedRecordingHarness::new();
        let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
            Some(Box::new(
                scripted_wavegen_link_failing_first_off_then_succeeding(),
            )),
            Some(Box::new(
                scripted_scope_link_failing_first_off_then_succeeding(),
            )),
        );
        harness
            .supervisor
            .install_test_bench_instruments(instruments, updates);
        wait_for_bench_failed(&harness.supervisor);
        harness.supervisor.set_bench_displays_required(true);
        wait_for_bench_darkened(&harness.supervisor);
        harness
            .supervisor
            .start_recording("retry-after-failure.mcap".to_owned(), 50)
            .expect("requeued displays off must verify and admit recording");
        assert!(matches!(
            harness.receiver.try_recv(),
            Ok(Control::StartRecording(_))
        ));
    }

    fn spare_bench_handle() -> native_instruments::BenchInstruments {
        native_instruments::BenchInstruments::start_with_links(None, None).0
    }

    fn sample_captured_displays() -> native_instruments::CapturedDisplaySettings {
        native_instruments::CapturedDisplaySettings {
            wavegen_display_on: Some(true),
            scope_waveform_intensity: Some(75),
            scope_labels_on: Some(true),
            scope_ch4_display_on: Some(true),
        }
    }

    #[test]
    fn bench_lifecycle_transition_table_accepts_valid_and_rejects_invalid() {
        let captured = sample_captured_displays();
        let mut lifecycle = BenchLifecycle::Stopped {
            persisted: PersistedCapture::Empty,
        };
        assert_eq!(lifecycle.desired(), BenchDesired::Off);
        let invalid = lifecycle
            .transition(BenchEvent::RecordingStarted)
            .expect_err("recording started while stopped");
        assert_eq!(
            invalid.to_string(),
            "invalid bench lifecycle transition: recording-started while stopped"
        );
        assert!(lifecycle.transition(BenchEvent::StartSpawned).is_err());
        assert!(
            lifecycle
                .transition(BenchEvent::StartInstalled(spare_bench_handle()))
                .is_err()
        );
        assert!(lifecycle.transition(BenchEvent::RecordingFinished).is_err());
        assert_eq!(
            lifecycle
                .transition(BenchEvent::SetDesired(BenchDesired::Off))
                .expect("stopped stays stopped without persisted captures"),
            BenchTransitionEffects::none()
        );
        assert!(matches!(lifecycle, BenchLifecycle::Stopped { .. }));
        assert_eq!(
            lifecycle
                .transition(BenchEvent::SetDesired(BenchDesired::On))
                .expect("stopped starts when desired on"),
            BenchTransitionEffects::one(BenchEffect::SpawnStart)
        );
        assert!(matches!(
            lifecycle,
            BenchLifecycle::Starting {
                desired: BenchDesired::On,
                ..
            }
        ));
        assert_eq!(
            lifecycle
                .transition(BenchEvent::SetDesired(BenchDesired::Off))
                .expect("starting desired flips off"),
            BenchTransitionEffects::none()
        );
        assert_eq!(
            lifecycle
                .transition(BenchEvent::SetDesired(BenchDesired::On))
                .expect("starting desired flips on"),
            BenchTransitionEffects::none()
        );
        assert_eq!(
            lifecycle
                .transition(BenchEvent::StartInstalled(spare_bench_handle()))
                .expect("starting installs handle"),
            BenchTransitionEffects::one(BenchEffect::SetDisplaysOff)
        );
        match &lifecycle {
            BenchLifecycle::Active {
                desired, recording, ..
            } => {
                assert_eq!(*desired, BenchDesired::On);
                assert_eq!(*recording, BenchRecordingPhase::Standby);
            }
            other => panic!("expected Active, got {}", other.state_name()),
        }
        assert!(
            lifecycle
                .transition(BenchEvent::StartInstalled(spare_bench_handle()))
                .is_err()
        );
        assert!(lifecycle.transition(BenchEvent::RecordingFinished).is_err());
        assert_eq!(
            lifecycle
                .transition(BenchEvent::RecordingStarted)
                .expect("recording starts while active and desired on"),
            BenchTransitionEffects::none()
        );
        assert!(lifecycle.transition(BenchEvent::RecordingStarted).is_err());
        assert_eq!(
            lifecycle
                .transition(BenchEvent::RecordingFinished)
                .expect("recording finishes"),
            BenchTransitionEffects::one(BenchEffect::SetDisplaysOn)
        );
        assert_eq!(
            lifecycle
                .transition(BenchEvent::SetDesired(BenchDesired::On))
                .expect("unchanged desired on reconciles displays off"),
            BenchTransitionEffects::one(BenchEffect::ReconcileDisplaysOff)
        );
        assert_eq!(
            lifecycle
                .transition(BenchEvent::SetDesired(BenchDesired::Off))
                .expect("desired off turns displays on"),
            BenchTransitionEffects::one(BenchEffect::SetDisplaysOn)
        );
        assert_eq!(
            lifecycle
                .transition(BenchEvent::SetDesired(BenchDesired::Off))
                .expect("unchanged desired off reconciles displays on"),
            BenchTransitionEffects::one(BenchEffect::ReconcileDisplaysOn)
        );
        assert_eq!(
            lifecycle
                .transition(BenchEvent::SetDesired(BenchDesired::On))
                .expect("desired on turns displays off"),
            BenchTransitionEffects::one(BenchEffect::SetDisplaysOff)
        );
        assert!(matches!(
            lifecycle,
            BenchLifecycle::Active {
                desired: BenchDesired::On,
                ..
            }
        ));
        assert_eq!(
            lifecycle
                .transition(BenchEvent::CapturesChanged(captured))
                .expect("first captures sync persists"),
            BenchTransitionEffects::one(BenchEffect::PersistCaptures(captured))
        );
        assert_eq!(lifecycle.persisted(), PersistedCapture::Empty);
        assert_eq!(
            lifecycle
                .transition(BenchEvent::PersistedWriteCompleted(captured))
                .expect("persisted write completes"),
            BenchTransitionEffects::none()
        );
        assert_eq!(lifecycle.persisted(), PersistedCapture::Present(captured));
        assert_eq!(
            lifecycle
                .transition(BenchEvent::CapturesChanged(captured))
                .expect("unchanged captures do not persist again"),
            BenchTransitionEffects::none()
        );
        assert_eq!(
            lifecycle
                .transition(BenchEvent::CapturesChanged(
                    native_instruments::CapturedDisplaySettings::default()
                ))
                .expect("cleared captures persist"),
            BenchTransitionEffects::one(BenchEffect::PersistCaptures(
                native_instruments::CapturedDisplaySettings::default()
            ))
        );
        let mut unsynced = BenchLifecycle::Stopped {
            persisted: PersistedCapture::NotYetSynced,
        };
        assert_eq!(
            unsynced
                .transition(BenchEvent::CapturesChanged(captured))
                .expect("first sync of unsynced captures persists"),
            BenchTransitionEffects::one(BenchEffect::PersistCaptures(captured))
        );
        assert_eq!(unsynced.persisted(), PersistedCapture::NotYetSynced);
    }

    #[test]
    fn bench_lifecycle_install_seeds_persisted_captures_and_failed_retries() {
        let captured = sample_captured_displays();
        let mut lifecycle = BenchLifecycle::Starting {
            desired: BenchDesired::Off,
            persisted: PersistedCapture::Present(captured),
        };
        assert_eq!(
            lifecycle
                .transition(BenchEvent::StartInstalled(spare_bench_handle()))
                .expect("install with seeded captures"),
            BenchTransitionEffects::many(vec![
                BenchEffect::SeedCaptures(captured),
                BenchEffect::SetDisplaysOn,
            ])
        );
        let mut stopped = BenchLifecycle::Stopped {
            persisted: PersistedCapture::Present(captured),
        };
        assert_eq!(
            stopped
                .transition(BenchEvent::SetDesired(BenchDesired::Off))
                .expect("persisted captures start recovery"),
            BenchTransitionEffects::one(BenchEffect::SpawnStart)
        );
        assert!(matches!(
            stopped,
            BenchLifecycle::Starting {
                desired: BenchDesired::Off,
                ..
            }
        ));
        assert_eq!(
            stopped
                .transition(BenchEvent::StartFailed("boom".to_owned()))
                .expect("start failure recorded"),
            BenchTransitionEffects::none()
        );
        match &stopped {
            BenchLifecycle::Failed {
                message, desired, ..
            } => {
                assert_eq!(message, "boom");
                assert_eq!(*desired, BenchDesired::Off);
            }
            other => panic!("expected Failed, got {}", other.state_name()),
        }
        assert_eq!(
            stopped
                .transition(BenchEvent::SetDesired(BenchDesired::On))
                .expect("failed retries when desired on"),
            BenchTransitionEffects::one(BenchEffect::SpawnStart)
        );
        assert!(matches!(
            stopped,
            BenchLifecycle::Starting {
                desired: BenchDesired::On,
                ..
            }
        ));
        assert!(stopped.transition(BenchEvent::RecordingStarted).is_err());
    }

    #[test]
    fn first_persisted_sync_writes_bench_capture_file() {
        let mut supervisor = Supervisor::new();
        let unique = std::env::temp_dir().join(format!(
            "prophesee-bench-captures-sync-test-{}.state",
            std::process::id()
        ));
        match std::fs::remove_file(&unique) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("remove stale bench capture file: {error}"),
        }
        supervisor.bench_state_path = unique.clone();
        *supervisor
            .bench_lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = BenchLifecycle::Stopped {
            persisted: PersistedCapture::Empty,
        };
        let captured = sample_captured_displays();
        supervisor.sync_persisted_bench_captures(captured);
        let contents =
            std::fs::read_to_string(&unique).expect("first sync must write capture file");
        assert!(contents.contains("wavegen_display_on=true"), "{contents}");
        assert!(
            contents.contains("scope_waveform_intensity=75"),
            "{contents}"
        );
        assert!(contents.contains("scope_labels_on=true"), "{contents}");
        assert!(contents.contains("scope_ch4_display_on=true"), "{contents}");
        {
            let lifecycle = supervisor
                .bench_lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            assert_eq!(lifecycle.persisted(), PersistedCapture::Present(captured));
        }
        match std::fs::remove_file(&unique) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("remove bench capture file: {error}"),
        }
    }

    #[test]
    fn captures_matching_seeded_persisted_capture_leave_file_unchanged() {
        let mut supervisor = Supervisor::new();
        let unique = std::env::temp_dir().join(format!(
            "prophesee-bench-captures-seeded-test-{}.state",
            std::process::id()
        ));
        let captured = sample_captured_displays();
        write_bench_captures(&unique, &captured).expect("write seeded bench captures");
        let before = std::fs::read_to_string(&unique).expect("read seeded bench captures");
        supervisor.bench_state_path = unique.clone();
        *supervisor
            .bench_lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = BenchLifecycle::Stopped {
            persisted: PersistedCapture::from_captures(read_bench_captures(&unique)),
        };
        supervisor.sync_persisted_bench_captures(captured);
        let after = std::fs::read_to_string(&unique).expect("read bench captures after sync");
        assert_eq!(before, after);
        match std::fs::remove_file(&unique) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("remove bench capture file: {error}"),
        }
    }

    #[test]
    fn first_persisted_sync_from_not_yet_synced_writes_bench_capture_file() {
        let mut supervisor = Supervisor::new();
        let unique = std::env::temp_dir().join(format!(
            "prophesee-bench-captures-unsynced-test-{}.state",
            std::process::id()
        ));
        match std::fs::remove_file(&unique) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("remove stale bench capture file: {error}"),
        }
        supervisor.bench_state_path = unique.clone();
        *supervisor
            .bench_lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = BenchLifecycle::Stopped {
            persisted: PersistedCapture::NotYetSynced,
        };
        let captured = sample_captured_displays();
        supervisor.sync_persisted_bench_captures(captured);
        let contents =
            std::fs::read_to_string(&unique).expect("first unsynced sync must write capture file");
        assert!(contents.contains("wavegen_display_on=true"), "{contents}");
        assert!(
            contents.contains("scope_waveform_intensity=75"),
            "{contents}"
        );
        {
            let lifecycle = supervisor
                .bench_lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            assert_eq!(lifecycle.persisted(), PersistedCapture::Present(captured));
        }
        match std::fs::remove_file(&unique) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("remove bench capture file: {error}"),
        }
    }

    #[test]
    fn bench_lifecycle_lenient_completions_absorbed_in_every_state() {
        let captured = sample_captured_displays();
        let mut stopped = BenchLifecycle::Stopped {
            persisted: PersistedCapture::Empty,
        };
        assert_eq!(
            stopped
                .transition(BenchEvent::CommandCompleted)
                .expect("command completed absorbed while stopped"),
            BenchTransitionEffects::none()
        );
        assert!(matches!(stopped, BenchLifecycle::Stopped { .. }));
        assert_eq!(
            stopped
                .transition(BenchEvent::PersistedWriteCompleted(captured))
                .expect("persisted write completed while stopped"),
            BenchTransitionEffects::none()
        );
        assert_eq!(stopped.persisted(), PersistedCapture::Present(captured));
        assert_eq!(
            stopped
                .transition(BenchEvent::CommandFailed("boom".to_owned()))
                .expect("command failed while stopped records failure"),
            BenchTransitionEffects::none()
        );
        match &stopped {
            BenchLifecycle::Failed {
                message,
                desired,
                persisted,
            } => {
                assert_eq!(message, "boom");
                assert_eq!(*desired, BenchDesired::Off);
                assert_eq!(*persisted, PersistedCapture::Present(captured));
            }
            other => panic!("expected Failed, got {}", other.state_name()),
        }
        let mut starting = BenchLifecycle::Starting {
            desired: BenchDesired::On,
            persisted: PersistedCapture::Empty,
        };
        assert_eq!(
            starting
                .transition(BenchEvent::CommandCompleted)
                .expect("command completed absorbed while starting"),
            BenchTransitionEffects::none()
        );
        assert!(matches!(
            starting,
            BenchLifecycle::Starting {
                desired: BenchDesired::On,
                ..
            }
        ));
        assert_eq!(
            starting
                .transition(BenchEvent::PersistWriteFailed("io".to_owned()))
                .expect("persist failure while starting records failure"),
            BenchTransitionEffects::none()
        );
        match &starting {
            BenchLifecycle::Failed {
                message, desired, ..
            } => {
                assert_eq!(message, "io");
                assert_eq!(*desired, BenchDesired::On);
            }
            other => panic!("expected Failed, got {}", other.state_name()),
        }
        let mut failed = BenchLifecycle::Failed {
            message: "first".to_owned(),
            desired: BenchDesired::On,
            persisted: PersistedCapture::Empty,
        };
        assert_eq!(
            failed
                .transition(BenchEvent::CommandCompleted)
                .expect("command completed absorbed while failed"),
            BenchTransitionEffects::none()
        );
        match &failed {
            BenchLifecycle::Failed { message, .. } => assert_eq!(message, "first"),
            other => panic!("expected Failed, got {}", other.state_name()),
        }
        assert_eq!(
            failed
                .transition(BenchEvent::CommandFailed("second".to_owned()))
                .expect("command failed while failed refreshes message"),
            BenchTransitionEffects::none()
        );
        match &failed {
            BenchLifecycle::Failed { message, .. } => assert_eq!(message, "second"),
            other => panic!("expected Failed, got {}", other.state_name()),
        }
        assert_eq!(
            failed
                .transition(BenchEvent::PersistedWriteCompleted(captured))
                .expect("persisted write completed while failed"),
            BenchTransitionEffects::none()
        );
        assert_eq!(failed.persisted(), PersistedCapture::Present(captured));
    }

    #[test]
    fn bench_lifecycle_recording_finished_undarkened_cases() {
        let mut lifecycle = BenchLifecycle::Starting {
            desired: BenchDesired::On,
            persisted: PersistedCapture::Empty,
        };
        lifecycle
            .transition(BenchEvent::StartInstalled(spare_bench_handle()))
            .expect("install handle");
        assert!(lifecycle.transition(BenchEvent::RecordingFinished).is_err());
        assert_eq!(
            lifecycle
                .transition(BenchEvent::RecordingFinishedUndarkened)
                .expect("undarkened restore while active desired on standby"),
            BenchTransitionEffects::one(BenchEffect::SetDisplaysOn)
        );
        match &lifecycle {
            BenchLifecycle::Active { recording, .. } => {
                assert_eq!(*recording, BenchRecordingPhase::Standby);
            }
            other => panic!("expected Active, got {}", other.state_name()),
        }
        lifecycle
            .transition(BenchEvent::RecordingStarted)
            .expect("recording starts");
        assert!(
            lifecycle
                .transition(BenchEvent::RecordingFinishedUndarkened)
                .is_err()
        );
        assert_eq!(
            lifecycle
                .transition(BenchEvent::RecordingFinished)
                .expect("recording finishes"),
            BenchTransitionEffects::one(BenchEffect::SetDisplaysOn)
        );
        lifecycle
            .transition(BenchEvent::SetDesired(BenchDesired::Off))
            .expect("desired off");
        assert!(
            lifecycle
                .transition(BenchEvent::RecordingFinishedUndarkened)
                .is_err()
        );
        let mut stopped = BenchLifecycle::Stopped {
            persisted: PersistedCapture::Empty,
        };
        assert!(
            stopped
                .transition(BenchEvent::RecordingFinishedUndarkened)
                .is_err()
        );
    }

    #[test]
    fn restoring_bench_displays_without_recording_turns_displays_back_on() {
        let harness = CalibratedRecordingHarness::new();
        let (instruments, updates) = native_instruments::BenchInstruments::start_with_links(
            Some(Box::new(scripted_wavegen_link())),
            Some(Box::new(scripted_scope_link())),
        );
        harness
            .supervisor
            .install_test_bench_instruments(instruments, updates);
        wait_for_bench_state(
            &harness.supervisor,
            native_instruments::InstrumentDisplayState::DarkConfirmed,
            native_instruments::InstrumentDisplayState::BlankedConfirmed,
        );
        harness.supervisor.restore_bench_displays_after_recording();
        wait_for_bench_state(
            &harness.supervisor,
            native_instruments::InstrumentDisplayState::Unknown,
            native_instruments::InstrumentDisplayState::Unknown,
        );
    }
}
