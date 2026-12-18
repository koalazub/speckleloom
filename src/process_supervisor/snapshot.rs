use super::*;
use native_stream_types::{FrameGeometry, FrameGeometryError};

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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionReason {
    NaturalEnd,
    OperatorStop,
    Failed,
}

pub fn completion_reason_for(phase: &Phase, stopping: bool) -> Option<CompletionReason> {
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

pub const PREVIEW_RGBA_BYTES_PER_PIXEL: usize = 4;
pub const PREVIEW_BACKGROUND_RGBA: [u8; 4] = [0, 0, 0, 255];
pub const PREVIEW_POSITIVE_RGBA: [u8; 4] = [255, 205, 0, 255];
pub const PREVIEW_NEGATIVE_RGBA: [u8; 4] = [0, 184, 255, 255];

pub const fn preview_palette_rgba(pixel: u8) -> [u8; 4] {
    match pixel {
        1 => PREVIEW_POSITIVE_RGBA,
        2 => PREVIEW_NEGATIVE_RGBA,
        _ => PREVIEW_BACKGROUND_RGBA,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewFrame {
    pub sequence: u64,
    pub sensor_clock_us: u64,
    pub positive_count: u64,
    pub negative_count: u64,
    pub width: u32,
    pub height: u32,
    pub pixels: Arc<[u8]>,
    pub sensor_width: u32,
    pub sensor_height: u32,
}

pub(crate) struct SnapshotStore {
    current: Mutex<Arc<Snapshot>>,
    revision: AtomicU64,
}

pub(crate) struct SnapshotGuard<'a> {
    guard: std::sync::MutexGuard<'a, Arc<Snapshot>>,
    revision: &'a AtomicU64,
    mutated: bool,
}

impl Drop for SnapshotGuard<'_> {
    fn drop(&mut self) {
        if self.mutated {
            self.revision.fetch_add(1, Ordering::Release);
        }
    }
}

impl std::fmt::Debug for SnapshotGuard<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.guard.fmt(formatter)
    }
}

impl std::ops::Deref for SnapshotGuard<'_> {
    type Target = Snapshot;

    fn deref(&self) -> &Snapshot {
        self.guard.as_ref()
    }
}

impl std::ops::DerefMut for SnapshotGuard<'_> {
    fn deref_mut(&mut self) -> &mut Snapshot {
        self.mutated = true;
        Arc::make_mut(&mut *self.guard)
    }
}

impl SnapshotStore {
    pub(super) fn new(snapshot: Snapshot) -> Self {
        Self {
            current: Mutex::new(Arc::new(snapshot)),
            revision: AtomicU64::new(0),
        }
    }

    pub(super) fn lock(&self) -> std::sync::LockResult<SnapshotGuard<'_>> {
        match self.current.lock() {
            Ok(guard) => Ok(SnapshotGuard {
                guard,
                revision: &self.revision,
                mutated: false,
            }),
            Err(poisoned) => Err(std::sync::PoisonError::new(SnapshotGuard {
                guard: poisoned.into_inner(),
                revision: &self.revision,
                mutated: false,
            })),
        }
    }

    pub(super) fn shared(&self) -> Arc<Snapshot> {
        match self.current.lock() {
            Ok(snapshot) => snapshot.clone(),
            Err(poisoned) => {
                eprintln!("snapshot store lock was poisoned: {poisoned}");
                poisoned.into_inner().clone()
            }
        }
    }

    pub(super) fn shared_with_revision(&self) -> (Arc<Snapshot>, u64) {
        let snapshot = match self.current.lock() {
            Ok(snapshot) => snapshot,
            Err(poisoned) => {
                eprintln!("snapshot store lock was poisoned: {poisoned}");
                poisoned.into_inner()
            }
        };
        (snapshot.clone(), self.revision.load(Ordering::Acquire))
    }

    pub(super) fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }
}

pub trait SnapshotCell {
    fn lock_snapshot(&self) -> SnapshotLock<'_>;
}

pub enum SnapshotLock<'a> {
    Plain(std::sync::MutexGuard<'a, Snapshot>),
    Shared(SnapshotGuard<'a>),
}

impl std::ops::Deref for SnapshotLock<'_> {
    type Target = Snapshot;

    fn deref(&self) -> &Snapshot {
        match self {
            Self::Plain(guard) => guard,
            Self::Shared(guard) => guard,
        }
    }
}

impl std::ops::DerefMut for SnapshotLock<'_> {
    fn deref_mut(&mut self) -> &mut Snapshot {
        match self {
            Self::Plain(guard) => guard,
            Self::Shared(guard) => guard,
        }
    }
}

impl SnapshotCell for Mutex<Snapshot> {
    fn lock_snapshot(&self) -> SnapshotLock<'_> {
        let guard = match self.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                eprintln!("snapshot lock was poisoned: {poisoned}");
                poisoned.into_inner()
            }
        };
        SnapshotLock::Plain(guard)
    }
}

impl SnapshotCell for SnapshotStore {
    fn lock_snapshot(&self) -> SnapshotLock<'_> {
        match self.lock() {
            Ok(guard) => SnapshotLock::Shared(guard),
            Err(poisoned) => {
                eprintln!("snapshot store lock was poisoned: {poisoned}");
                SnapshotLock::Shared(poisoned.into_inner())
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct SnapshotSource {
    inner: Weak<SnapshotStore>,
}

impl SnapshotSource {
    pub(crate) fn is_live(&self) -> bool {
        self.inner.strong_count() > 0
    }

    pub(crate) fn matches(&self, supervisor: &Supervisor) -> bool {
        self.inner.as_ptr() == Arc::as_ptr(&supervisor.inner)
    }
}

impl Supervisor {
    pub(crate) fn snapshot_source(&self) -> SnapshotSource {
        SnapshotSource {
            inner: Arc::downgrade(&self.inner),
        }
    }
}

impl PreviewFrame {
    pub fn from_compact(
        sequence: u64,
        sensor_clock_us: u64,
        pixels: impl Into<Arc<[u8]>>,
        width: u32,
        height: u32,
        sensor_width: u32,
        sensor_height: u32,
    ) -> Result<Self, FrameGeometryError> {
        let geometry = FrameGeometry::new(width, height, sensor_width, sensor_height)?;
        let pixels: Arc<[u8]> = pixels.into();
        geometry.validate_pixels(pixels.len())?;
        let mut positive_count = 0u64;
        let mut negative_count = 0u64;
        for &pixel in pixels.iter() {
            match pixel {
                1 => positive_count = positive_count.saturating_add(1),
                2 => negative_count = negative_count.saturating_add(1),
                _ => {}
            }
        }
        Ok(Self {
            sequence,
            sensor_clock_us,
            positive_count,
            negative_count,
            width: geometry.width(),
            height: geometry.height(),
            pixels,
            sensor_width: geometry.sensor().width(),
            sensor_height: geometry.sensor().height(),
        })
    }

    pub fn rgba_pixels(&self) -> Vec<u8> {
        let mut rgba = Vec::with_capacity(
            self.pixels
                .len()
                .saturating_mul(PREVIEW_RGBA_BYTES_PER_PIXEL),
        );
        for &pixel in self.pixels.iter() {
            rgba.extend_from_slice(&preview_palette_rgba(pixel));
        }
        rgba
    }
}

#[cfg(test)]
thread_local! {
    static SNAPSHOT_CLONES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn snapshot_clone_count_for_test() -> u64 {
    SNAPSHOT_CLONES.with(std::cell::Cell::get)
}

impl Clone for Snapshot {
    fn clone(&self) -> Self {
        #[cfg(test)]
        SNAPSHOT_CLONES.with(|count| count.set(count.get().saturating_add(1)));
        Self {
            phase: self.phase.clone(),
            completion_reason: self.completion_reason,
            message: self.message.clone(),
            elapsed: self.elapsed,
            output_bytes: self.output_bytes,
            event_rate: self.event_rate,
            frame: self.frame.clone(),
            total_events: self.total_events,
            stderr: self.stderr.clone(),
            session_errors: self.session_errors.clone(),
            diagnostics: self.diagnostics.clone(),
            source: self.source,
            camera_ready: self.camera_ready,
            device_capabilities: self.device_capabilities.clone(),
            configuration_state: self.configuration_state.clone(),
            acknowledged_configuration: self.acknowledged_configuration.clone(),
            configuration_error: self.configuration_error.clone(),
            pending_configuration_request: self.pending_configuration_request,
            pending_camera_reopen: self.pending_camera_reopen,
            control_delivery_failure: self.control_delivery_failure.clone(),
            replay_analysis_ready: self.replay_analysis_ready.clone(),
            hot_pixel: self.hot_pixel.clone(),
            hot_pixel_calibration: self.hot_pixel_calibration.clone(),
            recording_context: self.recording_context.clone(),
            recording_context_locked: self.recording_context_locked,
            recorded_context: self.recorded_context.clone(),
            recorded_context_path: self.recorded_context_path.clone(),
            piezo_frame: self.piezo_frame.clone(),
        }
    }
}

#[derive(Debug)]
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

impl Snapshot {
    #[cfg(test)]
    pub fn recording_error_category(
        &self,
    ) -> Option<crate::session_diagnostics::DiagnosticCategory> {
        self.diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.recording.error_category.as_deref())
            .map(crate::session_diagnostics::DiagnosticCategory::from_wire)
    }

    #[cfg(test)]
    pub fn raw_evidence_error_category(
        &self,
    ) -> Option<crate::session_diagnostics::DiagnosticCategory> {
        self.diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.recording.raw_evidence.error_category.as_deref())
            .map(crate::session_diagnostics::DiagnosticCategory::from_wire)
    }

    #[cfg(test)]
    pub fn derived_mcap_error_category(
        &self,
    ) -> Option<crate::session_diagnostics::DiagnosticCategory> {
        self.diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.recording.derived_mcap.error_category.as_deref())
            .map(crate::session_diagnostics::DiagnosticCategory::from_wire)
    }
}

pub fn raw_evidence_path(recording_path: &str) -> String {
    std::path::Path::new(recording_path)
        .with_extension("evt3")
        .to_string_lossy()
        .into_owned()
}

pub fn recording_destination_matches(recorded: Option<&str>, requested: Option<&str>) -> bool {
    let (Some(recorded), Some(requested)) = (recorded, requested) else {
        return false;
    };
    recorded == requested || recorded == raw_evidence_path(requested)
}

pub fn source_ready_for_recording(snapshot: &Snapshot) -> Result<(), String> {
    if snapshot.phase != Phase::Running
        || !matches!(
            snapshot.source,
            Some(capture_protocol::Source::Camera | capture_protocol::Source::Synthetic)
        )
        || (snapshot.source == Some(capture_protocol::Source::Camera) && !snapshot.camera_ready)
    {
        return Err("Recording requires an active camera or synthetic source.".into());
    }
    Ok(())
}

pub fn is_recording_in_progress(snapshot: &Snapshot) -> bool {
    if snapshot.recording_context_locked {
        return true;
    }
    if !matches!(snapshot.phase, Phase::Running | Phase::Stopping) {
        return false;
    }
    let Some(phase) = snapshot
        .diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.recording.phase)
    else {
        return false;
    };
    matches!(
        phase,
        capture_protocol::wire::RecordingPhase::Starting
            | capture_protocol::wire::RecordingPhase::Recording
            | capture_protocol::wire::RecordingPhase::Flushing
    )
}

pub fn recording_locked(snapshot: &Snapshot) -> bool {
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

pub fn reconcile_recording_context(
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
        || (recording.phase == Some(capture_protocol::wire::RecordingPhase::Idle)
            && recording.error.is_some())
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

pub fn validate_live_sensor_changes(
    before: &configuration::DeviceSensorConfiguration,
    after: &configuration::DeviceSensorConfiguration,
    capabilities: Option<&Evk4DeviceCapabilities>,
) -> Result<(), String> {
    use capture_protocol::wire::{AttributeId as Id, ChangeMode};

    let capabilities =
        capabilities.ok_or_else(|| "camera capabilities are not available".to_owned())?;
    for field in configuration::BiasField::ALL {
        if field.value(&before.biases) == field.value(&after.biases) {
            continue;
        }
        let id = field.id();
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
        let policy = field.bounds_policy_for(
            capabilities.model,
            &capabilities.driver_name,
            &capabilities.driver_version,
        );
        match policy.validate_capability_bounds(field, &descriptor.bounds) {
            Ok(
                configuration::BiasDescriptorBounds::Reported(_)
                | configuration::BiasDescriptorBounds::NativeThresholdWireRepresentation(_),
            ) => {}
            Ok(configuration::BiasDescriptorBounds::Unknown) => {
                return Err(format!(
                    "device-reported safe bounds are unavailable for {id:?}"
                ));
            }
            Err(_) => {
                return Err(match policy {
                    configuration::BiasBoundsPolicy::NativeThresholdRepresentation => {
                        format!("native threshold representation bounds are invalid for {id:?}")
                    }
                    configuration::BiasBoundsPolicy::ReportedSafeBounds => {
                        format!("device-reported safe bounds are unavailable for {id:?}")
                    }
                });
            }
        }
    }
    let changes = [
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
    }
    let mut bias_bounds = configuration::BiasBoundsTable::new();
    for field in configuration::BiasField::ALL {
        let Some(descriptor) = capabilities
            .attributes
            .iter()
            .find(|item| item.id == field.id())
        else {
            continue;
        };
        let policy = field.bounds_policy_for(
            capabilities.model,
            &capabilities.driver_name,
            &capabilities.driver_version,
        );
        match policy.validate_capability_bounds(field, &descriptor.bounds) {
            Ok(
                configuration::BiasDescriptorBounds::Reported(bounds)
                | configuration::BiasDescriptorBounds::NativeThresholdWireRepresentation(bounds),
            ) => {
                bias_bounds.insert(field, bounds);
            }
            Ok(configuration::BiasDescriptorBounds::Unknown) | Err(_) => {}
        }
    }
    configuration::validate_sensor_configuration(after, Some(&bias_bounds))
        .map_err(|error| error.to_string())
}

pub fn accept_configuration_state(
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

pub fn fail_pending_configuration(
    snapshot: &mut Snapshot,
    request: (u64, u64),
    error: &str,
) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_frame_conversion_preserves_palette_counts_and_rejects_invalid_bounds() {
        let pixels = [0, 1, 2, 1, 255, 0, 2, 1];
        let frame = PreviewFrame::from_compact(1, 10, pixels.to_vec(), 4, 2, 4, 2)
            .expect("valid preview frame");
        assert_eq!((frame.positive_count, frame.negative_count), (3, 2));
        assert_eq!(frame.width, 4);
        assert_eq!(frame.height, 2);
        assert_eq!(frame.pixels.as_ref(), pixels.as_slice());
        let bytes = frame.rgba_pixels();
        assert_eq!(bytes.len(), pixels.len() * PREVIEW_RGBA_BYTES_PER_PIXEL);
        assert_eq!(&bytes[0..4], &PREVIEW_BACKGROUND_RGBA);
        assert_eq!(&bytes[4..8], &PREVIEW_POSITIVE_RGBA);
        assert_eq!(&bytes[8..12], &PREVIEW_NEGATIVE_RGBA);
        assert_eq!(&bytes[16..20], &PREVIEW_BACKGROUND_RGBA);
        assert_eq!(preview_palette_rgba(3), PREVIEW_BACKGROUND_RGBA);
        assert!(PreviewFrame::from_compact(2, 20, vec![0], 2, 2, 2, 2).is_err());
        assert!(PreviewFrame::from_compact(3, 30, Vec::new(), 0, 1, 1, 1).is_err());
        assert!(PreviewFrame::from_compact(4, 40, Vec::new(), 1, 0, 1, 1).is_err());
        let edge_limit = native_stream_types::MAX_NATIVE_PREVIEW_EDGE;
        assert!(
            PreviewFrame::from_compact(
                5,
                50,
                vec![0; edge_limit as usize + 1],
                edge_limit + 1,
                1,
                edge_limit + 1,
                1,
            )
            .is_err()
        );
        let max_pixels = vec![1; edge_limit as usize];
        let max_frame =
            PreviewFrame::from_compact(6, 60, max_pixels.clone(), edge_limit, 1, edge_limit, 1)
                .expect("edge-limit preview frame");
        assert_eq!(max_frame.positive_count, u64::from(edge_limit));
        assert_eq!(max_frame.negative_count, 0);
        assert_eq!(
            max_frame.rgba_pixels().len(),
            max_pixels.len() * PREVIEW_RGBA_BYTES_PER_PIXEL
        );
    }

    #[test]
    fn snapshot_store_revision_advances_only_on_mutation_and_weak_views_stay_cheap() {
        let supervisor = Supervisor::new();
        let initial_revision = supervisor.snapshot_revision();
        let first = supervisor.snapshot_shared();
        let second = supervisor.snapshot_shared();
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(supervisor.snapshot_revision(), initial_revision);
        let weak = Arc::downgrade(&second);
        let (revisioned, revision) = supervisor.snapshot_shared_with_revision();
        assert_eq!(revision, initial_revision);
        assert!(Arc::ptr_eq(&revisioned, &first));
        drop(first);
        drop(second);
        drop(revisioned);
        assert_eq!(weak.strong_count(), 1);
        set(&supervisor.inner, &supervisor.notifications, |snapshot| {
            snapshot.message = "updated".into();
        });
        assert_eq!(supervisor.snapshot_revision(), initial_revision + 1);
        assert_eq!(weak.strong_count(), 0);
        assert!(weak.upgrade().is_none());
        let (updated, revision) = supervisor.snapshot_shared_with_revision();
        assert_eq!(revision, initial_revision + 1);
        assert_eq!(updated.message, "updated");
        drop(updated);
        let (shared, revision) = supervisor.snapshot_shared_with_revision();
        assert_eq!(revision, initial_revision + 1);
        assert_eq!(shared.message, "updated");
        let same = supervisor.snapshot_shared();
        assert!(Arc::ptr_eq(&shared, &same));
    }

    #[test]
    fn snapshot_source_tracks_supervisor_identity_through_clones_and_drop() {
        let supervisor = Supervisor::new();
        let source = supervisor.snapshot_source();
        let clone = supervisor.clone();
        let other = Supervisor::new();
        assert!(source.matches(&supervisor));
        assert!(source.matches(&clone));
        assert!(!source.matches(&other));
        drop(supervisor);
        assert!(source.is_live());
        drop(clone);
        assert!(!source.is_live());
        assert!(!source.matches(&other));
        let replacement = Supervisor::new();
        assert!(!source.matches(&replacement));
    }
}
