use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotPixelBaselineCancellationReason {
    CameraReopen,
    SessionGenerationChanged,
    SourceNotReady,
    CalibratedRecordingStopped,
    WorkerReported,
}

impl HotPixelBaselineCancellationReason {
    pub(super) fn copy(self) -> &'static str {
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
    pub(super) fn copy(self) -> String {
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
    pub(super) fn copy(self) -> String {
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
    pub(super) fn is_accepted(self) -> bool {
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

    pub(super) fn request_start(&mut self) -> Result<u64, HotPixelBaselineStartError> {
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

    pub(super) fn request_stop(&mut self) -> Result<u64, HotPixelBaselineStopError> {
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

    pub(super) fn fail(&mut self, generation: u64, message: &str) -> bool {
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

    pub(super) fn accept_report(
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

    pub(super) fn cancel(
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
    pub(super) fn copy(self) -> &'static str {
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

pub fn hot_pixel_baseline_status_copy(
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
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotPixelCalibrationStatus {
    Unavailable(HotPixelCalibrationUnavailableReason),
    AwaitingVerification,
    Current,
    Invalidated(HotPixelCalibrationInvalidationReason),
}

impl HotPixelCalibrationStatus {
    pub(super) fn copy(self) -> String {
        match self {
            Self::Unavailable(HotPixelCalibrationUnavailableReason::NoBaseline) => {
                "no hot-pixel baseline has been recorded".to_owned()
            }
            Self::AwaitingVerification => "still awaiting post-mask verification".to_owned(),
            Self::Current => "current".to_owned(),
            Self::Invalidated(reason) => {
                format!("no longer current because {}", reason.copy())
            }
        }
    }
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
    pub(super) evidence: HotPixelCalibrationEvidence,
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

    pub(super) fn begin_application(&mut self, record: HotPixelCalibrationRecord) {
        self.evidence = HotPixelCalibrationEvidence::AwaitingVerification {
            record: Box::new(record),
        };
    }

    pub(super) fn invalidate(&mut self, reason: HotPixelCalibrationInvalidationReason) {
        let record = match std::mem::take(&mut self.evidence) {
            HotPixelCalibrationEvidence::None => return,
            HotPixelCalibrationEvidence::AwaitingVerification { record }
            | HotPixelCalibrationEvidence::Current { record, .. }
            | HotPixelCalibrationEvidence::Invalidated { record, .. } => record,
        };
        self.evidence = HotPixelCalibrationEvidence::Invalidated { record, reason };
    }

    pub(super) fn camera_reopen_submitted(&mut self) {
        if matches!(
            self.evidence,
            HotPixelCalibrationEvidence::None
                | HotPixelCalibrationEvidence::AwaitingVerification { .. }
        ) {
            return;
        }
        self.invalidate(HotPixelCalibrationInvalidationReason::CameraReopenSubmitted);
    }

    pub(super) fn camera_reopened(&mut self, session_generation: u64, requested_generation: u64) {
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

    pub(super) fn session_generation_changed(&mut self) {
        self.invalidate(HotPixelCalibrationInvalidationReason::SessionGenerationChanged);
    }

    pub(super) fn configuration_rejected(&mut self, session_generation: u64, request_id: u64) {
        if self.record().is_some_and(|record| {
            record.applied_session_generation == session_generation
                && record.configuration_request_id == request_id
        }) {
            self.invalidate(HotPixelCalibrationInvalidationReason::ConfigurationRejected);
        }
    }

    pub(super) fn observe_applied_mask(&mut self, mask: &[u64]) {
        if self
            .record()
            .is_some_and(|record| record.applied_mask_words.as_slice() != mask)
        {
            self.invalidate(HotPixelCalibrationInvalidationReason::MaskChanged);
        }
    }

    pub(super) fn attach_post_mask_report(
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

pub fn hot_pixel_active_profile(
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

pub fn hot_pixel_calibration_record(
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
        let occupied_slot = match occupied.get(slot) {
            Some(occupied) => *occupied,
            None => {
                return Err("hot-pixel calibration slot index is invalid or repeated".into());
            }
        };
        if occupied_slot {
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
        let Some(occupied_slot) = occupied.get_mut(slot) else {
            return Err("hot-pixel calibration slot index is invalid or repeated".into());
        };
        *occupied_slot = true;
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

pub fn active_hot_pixel_mask(snapshot: &Snapshot) -> Option<&[u64]> {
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

pub fn attach_hot_pixel_calibration_verification(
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

pub fn fail_hot_pixel_request(snapshot: &mut Snapshot, generation: u64, message: &str) {
    snapshot.hot_pixel.fail(generation, message);
}

pub fn encode_hot_pixel_stop(generation: u64) -> Result<Vec<u8>, String> {
    capture_protocol::encode_hot_pixel_baseline_command(UiCommand::StopHotPixelBaseline, generation)
        .map_err(|error| format!("could not encode the hot-pixel baseline command: {error}"))
}

pub fn issue_hot_pixel_stop(sender: &SyncSender<Control>, generation: u64) -> Result<(), String> {
    let bytes = encode_hot_pixel_stop(generation)?;
    sender
        .try_send(Control::HotPixelBaseline(bytes, generation))
        .map_err(|error| match error {
            mpsc::TrySendError::Full(_) => "capture control queue is full".to_owned(),
            mpsc::TrySendError::Disconnected(_) => "capture control is disconnected".to_owned(),
        })
        .map(|_| ())
}

pub fn source_ready_for_hot_pixel(snapshot: &Snapshot) -> bool {
    snapshot.source == Some(capture_protocol::Source::Camera)
        && snapshot.phase == Phase::Running
        && snapshot.camera_ready
}

pub fn reconcile_hot_pixel_baseline_readiness(snapshot: &mut Snapshot) -> Option<u64> {
    if source_ready_for_hot_pixel(snapshot) {
        return None;
    }
    snapshot
        .hot_pixel
        .cancel(HotPixelBaselineCancellationReason::SourceNotReady)
        .map(|cancellation| cancellation.generation)
}

pub fn accept_hot_pixel_baseline_report(
    snapshot: &mut Snapshot,
    report: HotPixelBaselineReport,
) -> bool {
    let disposition = snapshot.hot_pixel.accept_report(&report);
    if disposition.is_accepted() {
        attach_hot_pixel_calibration_verification(snapshot, &report);
    }
    disposition.is_accepted()
}

impl Supervisor {
    pub fn start_hot_pixel_baseline(&self) -> Result<u64, String> {
        let sender = match self.control.lock() {
            Ok(guard) => guard
                .clone()
                .ok_or_else(|| "capture is not active".to_owned())?,
            Err(error) => {
                return Err(format!("capture control is unavailable: {error}"));
            }
        };
        let mut active = match self.inner.lock() {
            Ok(guard) => guard,
            Err(error) => {
                return Err(format!("capture state is unavailable: {error}"));
            }
        };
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
        let sender = match self.control.lock() {
            Ok(guard) => guard
                .clone()
                .ok_or_else(|| "capture is not active".to_owned())?,
            Err(error) => {
                return Err(format!("capture control is unavailable: {error}"));
            }
        };
        let mut active = match self.inner.lock() {
            Ok(guard) => guard,
            Err(error) => {
                return Err(format!("capture state is unavailable: {error}"));
            }
        };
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
        if let Some(sender) = sender
            && let Err(error) = issue_hot_pixel_stop(&sender, cancellation.generation)
        {
            eprintln!("hot-pixel baseline cancellation could not be sent: {error}");
        }
        drop(active);
        self.notifications.notify();
        self.signal_worker(WakeReason::Control);
        Some(cancellation.generation)
    }
}
