use std::mem::size_of;
use std::sync::Arc;
use std::time::Duration;

use capture_protocol_core::configuration::VisualizationSettings;
use capture_protocol_core::wire;
use native_stream_types::{NativeBatch, NativePreviewFrame, SensorGeometry, SensorGeometryError};

use crate::category::FailureCategory;
use crate::config::{ConfigurationError, validate_visualization_settings};
use crate::display_policy::{
    AppliedDisplay, AutomaticDisplayController, DisplayPolicyError, SensorBatch,
};
use crate::ports::CapturedBatch;
use crate::time::MonoTime;

pub const MAX_ACCUMULATION_MS: u32 = 10_000;
pub const PREVIEW_SLOT_BYTES_LIMIT: usize = 64 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewSettings {
    pub accumulation_ms: u32,
    pub target_fps: u16,
    pub paused: bool,
    pub generation: u64,
    pub display_mode: wire::DisplayMode,
    pub display_preset: wire::DisplayPreset,
}

impl Default for PreviewSettings {
    fn default() -> Self {
        Self {
            accumulation_ms: 50,
            target_fps: 120,
            paused: false,
            generation: 0,
            display_mode: wire::DisplayMode::Manual,
            display_preset: wire::DisplayPreset::Balanced,
        }
    }
}

impl PreviewSettings {
    pub fn visualization(&self) -> VisualizationSettings {
        VisualizationSettings {
            accumulation_ms: self.accumulation_ms,
            target_fps: self.target_fps,
            display_mode: self.display_mode,
            display_preset: self.display_preset,
            sampling_policy: wire::VisualizationSamplingPolicy::ReplaceLatest,
        }
    }

    pub fn validate(&self) -> Result<(), PreviewFailure> {
        validate_visualization_settings(&self.visualization())
            .map_err(|source| PreviewFailure::Settings { source })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewFailureKind {
    Init,
    Settings,
    Update,
    Frame,
    Slot,
    Protocol,
}

impl PreviewFailureKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Init => "init",
            Self::Settings => "settings",
            Self::Update => "update",
            Self::Frame => "frame",
            Self::Slot => "slot",
            Self::Protocol => "protocol",
        }
    }
}

#[derive(Clone, Debug)]
pub struct PreviewBackendError {
    source: Arc<dyn std::error::Error + Send + Sync + 'static>,
}

impl PreviewBackendError {
    pub fn new<E>(source: E) -> Self
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        Self {
            source: Arc::new(source),
        }
    }

    pub fn downcast_ref<E>(&self) -> Option<&E>
    where
        E: std::error::Error + 'static,
    {
        self.source.downcast_ref::<E>()
    }
}

impl std::fmt::Display for PreviewBackendError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self.source.as_ref(), formatter)
    }
}

impl PartialEq for PreviewBackendError {
    fn eq(&self, other: &Self) -> bool {
        self.source.to_string() == other.source.to_string()
    }
}

impl Eq for PreviewBackendError {}

impl std::error::Error for PreviewBackendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        let source: &(dyn std::error::Error + 'static) = self.source.as_ref();
        Some(source)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
struct PreviewMessageError(String);

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PreviewFailure {
    #[error("preview settings are invalid: {source}")]
    Settings {
        #[source]
        source: ConfigurationError,
    },
    #[error("invalid preview transition from {from:?} to {to:?}")]
    IllegalTransition {
        from: PreviewLifecycleState,
        to: PreviewLifecycleState,
    },
    #[error("preview display policy failed: {source}")]
    DisplayPolicy {
        #[source]
        source: DisplayPolicyError,
    },
    #[error("preview input was rejected: {source}")]
    Slot {
        #[source]
        source: SlotError,
    },
    #[error("preview frame geometry is invalid: {source}")]
    FrameGeometry {
        #[source]
        source: SensorGeometryError,
    },
    #[error("preview frame exceeds the sensor geometry")]
    FrameExceedsSensor,
    #[error("preview frame pixel count is invalid: expected {expected} pixels, received {actual}")]
    FramePixelCount { expected: usize, actual: usize },
    #[error("preview frame pixels are invalid: {source}")]
    FramePixels {
        #[source]
        source: capture_protocol_core::ProtocolError,
    },
    #[error("preview frame packet failed: {source}")]
    FramePacket {
        #[source]
        source: capture_protocol_core::ProtocolError,
    },
    #[error("preview backend {kind:?} failed: {source}")]
    Backend {
        kind: PreviewFailureKind,
        #[source]
        source: PreviewBackendError,
    },
}

impl PreviewFailure {
    pub fn new(kind: PreviewFailureKind, message: impl Into<String>) -> Self {
        Self::Backend {
            kind,
            source: PreviewBackendError::new(PreviewMessageError(message.into())),
        }
    }

    pub fn backend<E>(kind: PreviewFailureKind, source: E) -> Self
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        Self::Backend {
            kind,
            source: PreviewBackendError::new(source),
        }
    }

    pub fn kind(&self) -> PreviewFailureKind {
        match self {
            Self::Settings { .. } | Self::IllegalTransition { .. } | Self::DisplayPolicy { .. } => {
                PreviewFailureKind::Settings
            }
            Self::Slot { .. } => PreviewFailureKind::Slot,
            Self::FrameGeometry { .. }
            | Self::FrameExceedsSensor
            | Self::FramePixelCount { .. }
            | Self::FramePixels { .. } => PreviewFailureKind::Frame,
            Self::FramePacket { .. } => PreviewFailureKind::Protocol,
            Self::Backend { kind, .. } => *kind,
        }
    }

    pub fn message(&self) -> String {
        self.to_string()
    }

    pub fn category(&self) -> FailureCategory {
        match self.kind() {
            PreviewFailureKind::Init => FailureCategory::PreviewInit,
            PreviewFailureKind::Settings | PreviewFailureKind::Slot => {
                FailureCategory::PreviewSettings
            }
            PreviewFailureKind::Update => FailureCategory::PreviewUpdate,
            PreviewFailureKind::Frame | PreviewFailureKind::Protocol => {
                FailureCategory::PreviewFrame
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewLifecycleState {
    Idle,
    Live,
    Paused,
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PreviewState {
    Idle {
        settings: PreviewSettings,
    },
    Live {
        settings: PreviewSettings,
    },
    Paused {
        settings: PreviewSettings,
    },
    Failed {
        generation: u64,
        failure: PreviewFailure,
    },
}

impl PreviewState {
    pub fn lifecycle(&self) -> PreviewLifecycleState {
        match self {
            Self::Idle { .. } => PreviewLifecycleState::Idle,
            Self::Live { .. } => PreviewLifecycleState::Live,
            Self::Paused { .. } => PreviewLifecycleState::Paused,
            Self::Failed { .. } => PreviewLifecycleState::Failed,
        }
    }

    pub fn settings(&self) -> Option<&PreviewSettings> {
        match self {
            Self::Idle { settings } | Self::Live { settings } | Self::Paused { settings } => {
                Some(settings)
            }
            Self::Failed { .. } => None,
        }
    }

    pub fn is_paused(&self) -> bool {
        matches!(self, Self::Paused { .. })
    }
}

pub fn preview_transition_legal(from: PreviewLifecycleState, to: PreviewLifecycleState) -> bool {
    matches!(
        (from, to),
        (
            PreviewLifecycleState::Idle,
            PreviewLifecycleState::Idle
                | PreviewLifecycleState::Live
                | PreviewLifecycleState::Paused
                | PreviewLifecycleState::Failed
        ) | (
            PreviewLifecycleState::Live,
            PreviewLifecycleState::Live
                | PreviewLifecycleState::Paused
                | PreviewLifecycleState::Idle
                | PreviewLifecycleState::Failed
        ) | (
            PreviewLifecycleState::Paused,
            PreviewLifecycleState::Paused
                | PreviewLifecycleState::Live
                | PreviewLifecycleState::Idle
                | PreviewLifecycleState::Failed
        ) | (
            PreviewLifecycleState::Failed,
            PreviewLifecycleState::Live | PreviewLifecycleState::Idle
        )
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotCounters {
    pub publications: u64,
    pub replacements: u64,
    pub takes: u64,
    pub rejected: u64,
    pub pending_bytes: usize,
    pub pending_items: usize,
    pub closed: bool,
}

pub trait RetainedBytes {
    fn retained_bytes(&self) -> usize;
}

impl RetainedBytes for CapturedBatch {
    fn retained_bytes(&self) -> usize {
        CapturedBatch::retained_bytes(self)
    }
}

impl RetainedBytes for NativeBatch {
    fn retained_bytes(&self) -> usize {
        NativeBatch::retained_bytes(self)
    }
}

impl<T: RetainedBytes + ?Sized> RetainedBytes for Arc<T> {
    fn retained_bytes(&self) -> usize {
        self.as_ref().retained_bytes()
    }
}

#[derive(Debug)]
pub struct PreviewInput<B = CapturedBatch> {
    pub batch: Option<Arc<B>>,
    pub settings: PreviewSettings,
}

impl<B> Clone for PreviewInput<B> {
    fn clone(&self) -> Self {
        Self {
            batch: self.batch.clone(),
            settings: self.settings.clone(),
        }
    }
}

impl<B: PartialEq> PartialEq for PreviewInput<B> {
    fn eq(&self, other: &Self) -> bool {
        self.batch == other.batch && self.settings == other.settings
    }
}

impl<B: RetainedBytes> RetainedBytes for PreviewInput<B> {
    fn retained_bytes(&self) -> usize {
        size_of::<Self>().saturating_add(
            self.batch
                .as_ref()
                .map_or(0, |batch| batch.retained_bytes()),
        )
    }
}

pub trait PreviewSlotItem {
    fn carries_batch(&self) -> bool;
}

impl<B> PreviewSlotItem for PreviewInput<B> {
    fn carries_batch(&self) -> bool {
        self.batch.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SlotError {
    #[error("preview replace-latest slot is closed")]
    Closed,
    #[error("preview input of {bytes} bytes exceeded the {limit}-byte replace-latest slot bound")]
    ItemTooLarge { bytes: usize, limit: usize },
}

pub struct ReplaceLatestSlot<T: RetainedBytes> {
    pending: Option<T>,
    max_bytes: usize,
    publications: u64,
    replacements: u64,
    takes: u64,
    rejected: u64,
    pending_bytes: usize,
    closed: bool,
}

impl<T: RetainedBytes> ReplaceLatestSlot<T> {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            pending: None,
            max_bytes,
            publications: 0,
            replacements: 0,
            takes: 0,
            rejected: 0,
            pending_bytes: 0,
            closed: false,
        }
    }

    pub fn publish(&mut self, item: T) -> Result<Option<T>, SlotError> {
        if self.closed {
            self.rejected = self.rejected.saturating_add(1);
            return Err(SlotError::Closed);
        }
        let bytes = item.retained_bytes();
        if bytes > self.max_bytes {
            self.rejected = self.rejected.saturating_add(1);
            return Err(SlotError::ItemTooLarge {
                bytes,
                limit: self.max_bytes,
            });
        }
        let replaced = self.pending.replace(item);
        self.pending_bytes = bytes;
        self.publications = self.publications.saturating_add(1);
        if replaced.is_some() {
            self.replacements = self.replacements.saturating_add(1);
        }
        Ok(replaced)
    }

    pub fn peek(&self) -> Option<&T> {
        self.pending.as_ref()
    }

    pub fn take(&mut self) -> Option<T> {
        let item = self.pending.take();
        if item.is_some() {
            self.pending_bytes = 0;
            self.takes = self.takes.saturating_add(1);
        }
        item
    }

    pub fn close(&mut self) {
        self.closed = true;
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn counters(&self) -> SlotCounters {
        SlotCounters {
            publications: self.publications,
            replacements: self.replacements,
            takes: self.takes,
            rejected: self.rejected,
            pending_bytes: self.pending_bytes,
            pending_items: usize::from(self.pending.is_some()),
            closed: self.closed,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayCadenceCore {
    interval_ns: u64,
    next_frame_ns: u64,
    previous_publication_ns: Option<u64>,
}

impl DisplayCadenceCore {
    pub fn new(target_fps: u16, now: MonoTime) -> Self {
        let interval_ns = interval_nanoseconds(target_fps);
        Self {
            interval_ns,
            next_frame_ns: now.nanoseconds(),
            previous_publication_ns: None,
        }
    }

    fn set_interval(&mut self, target_fps: u16, now: MonoTime) {
        self.interval_ns = interval_nanoseconds(target_fps);
        self.next_frame_ns = match self.previous_publication_ns {
            Some(previous) => previous.saturating_add(self.interval_ns),
            None => now.nanoseconds(),
        };
    }

    pub fn set_target_fps(&mut self, target_fps: u16, now: MonoTime) {
        self.set_interval(target_fps, now);
    }

    pub fn clear_publication(&mut self, now: MonoTime) {
        self.previous_publication_ns = None;
        self.next_frame_ns = now.nanoseconds();
    }

    pub fn deadline(&self) -> MonoTime {
        MonoTime::from_nanoseconds(self.next_frame_ns)
    }

    pub fn interval(&self) -> Duration {
        Duration::from_nanos(self.interval_ns)
    }

    pub fn is_due(&self, now: MonoTime) -> bool {
        now.nanoseconds() >= self.next_frame_ns
    }

    pub fn published(&mut self, now: MonoTime) -> f64 {
        let fps = self
            .previous_publication_ns
            .and_then(|previous| now.nanoseconds().checked_sub(previous))
            .filter(|nanos| *nanos > 0)
            .map_or(0.0, |nanos| 1_000_000_000.0 / nanos as f64);
        self.previous_publication_ns = Some(now.nanoseconds());
        self.next_frame_ns = now.nanoseconds().saturating_add(self.interval_ns);
        fps
    }
}

fn interval_nanoseconds(target_fps: u16) -> u64 {
    let fps = f64::from(target_fps.max(1));
    let nanos = (1_000_000_000.0 / fps).round();
    if nanos.is_finite() && nanos >= 0.0 && nanos <= u64::MAX as f64 {
        nanos as u64
    } else {
        u64::MAX
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PreviewStats {
    pub sequence: u64,
    pub accumulation_ms: u32,
    pub fps: f64,
    pub paused: bool,
    pub skipped_batches: u64,
    pub processing_ms: f64,
    pub applied_generation: u64,
    pub applied_settings: Option<VisualizationSettings>,
    pub display_policy: Option<AppliedDisplay>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameImage {
    pub width: u32,
    pub height: u32,
    pub sensor_width: u32,
    pub sensor_height: u32,
    pub sensor_clock_us: u64,
    pub pixels: Vec<u8>,
}

pub trait PreviewFrameView {
    fn width(&self) -> u32;
    fn height(&self) -> u32;
    fn sensor_width(&self) -> u32;
    fn sensor_height(&self) -> u32;
    fn sensor_clock_us(&self) -> u64;
    fn pixels(&self) -> &[u8];
}

impl PreviewFrameView for FrameImage {
    fn width(&self) -> u32 {
        self.width
    }

    fn height(&self) -> u32 {
        self.height
    }

    fn sensor_width(&self) -> u32 {
        self.sensor_width
    }

    fn sensor_height(&self) -> u32 {
        self.sensor_height
    }

    fn sensor_clock_us(&self) -> u64 {
        self.sensor_clock_us
    }

    fn pixels(&self) -> &[u8] {
        &self.pixels
    }
}

impl PreviewFrameView for NativePreviewFrame {
    fn width(&self) -> u32 {
        self.width
    }

    fn height(&self) -> u32 {
        self.height
    }

    fn sensor_width(&self) -> u32 {
        self.sensor_width
    }

    fn sensor_height(&self) -> u32 {
        self.sensor_height
    }

    fn sensor_clock_us(&self) -> u64 {
        self.sensor_clock_us
    }

    fn pixels(&self) -> &[u8] {
        &self.pixels
    }
}

impl<T: PreviewFrameView + ?Sized> PreviewFrameView for &T {
    fn width(&self) -> u32 {
        <T as PreviewFrameView>::width(*self)
    }

    fn height(&self) -> u32 {
        <T as PreviewFrameView>::height(*self)
    }

    fn sensor_width(&self) -> u32 {
        <T as PreviewFrameView>::sensor_width(*self)
    }

    fn sensor_height(&self) -> u32 {
        <T as PreviewFrameView>::sensor_height(*self)
    }

    fn sensor_clock_us(&self) -> u64 {
        <T as PreviewFrameView>::sensor_clock_us(*self)
    }

    fn pixels(&self) -> &[u8] {
        <T as PreviewFrameView>::pixels(*self)
    }
}

pub trait PreviewRenderer {
    fn configure(
        &mut self,
        geometry: SensorGeometry,
        accumulation_ms: u32,
    ) -> Result<(), PreviewFailure>;

    fn reset(&mut self) -> Result<(), PreviewFailure>;

    fn update(&mut self, batch: &CapturedBatch, now: MonoTime) -> Result<(), PreviewFailure>;

    fn render(&mut self, sequence: u64, sensor_clock_us: u64)
    -> Result<FrameImage, PreviewFailure>;
}

pub trait PreviewBackend {
    type Batch: RetainedBytes + SensorBatch;
    type Frame<'a>: PreviewFrameView
    where
        Self: 'a;

    fn configure_settings(
        &mut self,
        geometry: SensorGeometry,
        accumulation_ms: u32,
    ) -> Result<(), PreviewFailure>;

    fn reset(&mut self) -> Result<(), PreviewFailure>;

    fn configure_display(
        &mut self,
        geometry: SensorGeometry,
        accumulation_ms: u32,
    ) -> Result<(), PreviewFailure>;

    fn update(&mut self, batch: &Self::Batch, now: MonoTime) -> Result<(), PreviewFailure>;

    fn render<'a>(
        &'a mut self,
        sequence: u64,
        sensor_clock_us: u64,
    ) -> Result<Self::Frame<'a>, PreviewFailure>;

    fn frame_packet_failure(error: capture_protocol_core::ProtocolError) -> PreviewFailure {
        PreviewFailure::FramePacket { source: error }
    }
}

impl<R: PreviewRenderer> PreviewBackend for R {
    type Batch = CapturedBatch;
    type Frame<'a>
        = FrameImage
    where
        Self: 'a;

    fn configure_settings(
        &mut self,
        geometry: SensorGeometry,
        accumulation_ms: u32,
    ) -> Result<(), PreviewFailure> {
        PreviewRenderer::configure(self, geometry, accumulation_ms)
    }

    fn reset(&mut self) -> Result<(), PreviewFailure> {
        PreviewRenderer::reset(self)
    }

    fn configure_display(
        &mut self,
        geometry: SensorGeometry,
        accumulation_ms: u32,
    ) -> Result<(), PreviewFailure> {
        PreviewRenderer::configure(self, geometry, accumulation_ms)
    }

    fn update(&mut self, batch: &CapturedBatch, now: MonoTime) -> Result<(), PreviewFailure> {
        PreviewRenderer::update(self, batch, now)
    }

    fn render<'a>(
        &'a mut self,
        sequence: u64,
        sensor_clock_us: u64,
    ) -> Result<Self::Frame<'a>, PreviewFailure> {
        PreviewRenderer::render(self, sequence, sensor_clock_us)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FramePacketInfo {
    pub sequence: u64,
    pub width: u32,
    pub height: u32,
    pub sensor_width: u32,
    pub sensor_height: u32,
    pub sensor_clock_us: u64,
    pub pixel_bytes: usize,
    pub interval_ns: u64,
    pub immediate: bool,
    pub skipped_batches: u64,
    pub processing_ms: f64,
    pub display_adjustment: Option<capture_protocol_core::DisplayAdjustmentReport>,
}

#[derive(Debug)]
pub struct RenderedPreviewFrame {
    pub packet: Vec<u8>,
    pub info: FramePacketInfo,
}

struct RenderedFrameParts {
    packet: Vec<u8>,
    width: u32,
    height: u32,
    sensor_width: u32,
    sensor_height: u32,
    sensor_clock_us: u64,
    pixel_bytes: usize,
}

#[derive(Debug)]
pub enum PreviewWorkerOutput {
    Idle,
    SettingsApplied {
        generation: u64,
        paused: bool,
        clear_frame: bool,
        force_diagnostics: bool,
        wake_session: bool,
    },
    BatchApplied {
        applied_generation: u64,
        processing_ms: f64,
        skipped_batches: u64,
        force_diagnostics: bool,
        wake_session: bool,
    },
    Frame(Box<RenderedPreviewFrame>),
    Failed(PreviewFailure),
}

pub struct PreviewPipeline<R: PreviewBackend> {
    geometry: SensorGeometry,
    state: PreviewState,
    next_generation: u64,
    stats: PreviewStats,
    cadence: DisplayCadenceCore,
    renderer: R,
    display_controller: Option<AutomaticDisplayController>,
    worker_generation: Option<u64>,
    dirty: bool,
    processing: Duration,
    last_sensor_clock_us: u64,
    slot: ReplaceLatestSlot<PreviewInput<R::Batch>>,
    pending_failure: Option<PreviewFailure>,
}

impl<R: PreviewBackend> PreviewPipeline<R> {
    pub fn new(
        geometry: SensorGeometry,
        settings: PreviewSettings,
        renderer: R,
        now: MonoTime,
    ) -> Result<Self, PreviewFailure> {
        settings.validate()?;
        let state = if settings.paused {
            PreviewState::Paused {
                settings: settings.clone(),
            }
        } else {
            PreviewState::Live {
                settings: settings.clone(),
            }
        };
        let mut cadence = DisplayCadenceCore::new(settings.target_fps, now);
        if settings.paused {
            cadence.clear_publication(now);
        }
        let stats = PreviewStats {
            accumulation_ms: settings.accumulation_ms,
            paused: settings.paused,
            applied_generation: settings.generation,
            applied_settings: Some(settings.visualization()),
            ..PreviewStats::default()
        };
        Ok(Self {
            geometry,
            state,
            next_generation: settings.generation,
            stats,
            cadence,
            renderer,
            display_controller: None,
            worker_generation: None,
            dirty: false,
            processing: Duration::ZERO,
            last_sensor_clock_us: 0,
            slot: ReplaceLatestSlot::new(PREVIEW_SLOT_BYTES_LIMIT),
            pending_failure: None,
        })
    }

    pub fn geometry(&self) -> SensorGeometry {
        self.geometry
    }

    pub fn state(&self) -> &PreviewState {
        &self.state
    }

    pub fn stats(&self) -> &PreviewStats {
        &self.stats
    }

    pub fn slot(&self) -> &ReplaceLatestSlot<PreviewInput<R::Batch>> {
        &self.slot
    }

    pub fn slot_mut(&mut self) -> &mut ReplaceLatestSlot<PreviewInput<R::Batch>> {
        &mut self.slot
    }

    pub fn renderer_mut(&mut self) -> &mut R {
        &mut self.renderer
    }

    pub fn is_paused(&self) -> bool {
        self.state.is_paused()
    }

    pub fn current_settings(&self) -> Option<&PreviewSettings> {
        self.state.settings()
    }

    pub fn has_worker_work(&self) -> bool {
        self.slot.has_pending() || self.pending_failure.is_some()
    }

    pub fn worker_deadline(&self) -> Option<MonoTime> {
        if self.dirty && !self.state.is_paused() && self.pending_failure.is_none() {
            Some(self.cadence.deadline())
        } else {
            None
        }
    }

    pub fn update_settings(
        &mut self,
        settings: PreviewSettings,
        now: MonoTime,
    ) -> Result<PreviewWorkerOutput, PreviewFailure> {
        settings.validate()?;
        let previous = self.state.lifecycle();
        let next = if settings.paused {
            PreviewLifecycleState::Paused
        } else {
            PreviewLifecycleState::Live
        };
        if !preview_transition_legal(previous, next) {
            let failure = PreviewFailure::IllegalTransition {
                from: previous,
                to: next,
            };
            self.fail(failure.clone());
            return Ok(PreviewWorkerOutput::Failed(failure));
        }
        let changed_generation = Some(settings.generation) != self.worker_generation;
        self.next_generation = self.next_generation.max(settings.generation);
        self.state = if settings.paused {
            PreviewState::Paused {
                settings: settings.clone(),
            }
        } else {
            PreviewState::Live {
                settings: settings.clone(),
            }
        };
        if changed_generation {
            self.cadence.set_target_fps(settings.target_fps, now);
            self.dirty = false;
        }
        if settings.paused {
            self.dirty = false;
            self.cadence.clear_publication(now);
        }
        self.stats.paused = settings.paused;
        self.stats.applied_generation = settings.generation;
        self.stats.applied_settings = Some(settings.visualization());
        self.stats.error = None;
        Ok(PreviewWorkerOutput::SettingsApplied {
            generation: settings.generation,
            paused: settings.paused,
            clear_frame: settings.paused,
            force_diagnostics: changed_generation,
            wake_session: changed_generation,
        })
    }

    pub fn submit_batch(&mut self, batch: Arc<R::Batch>, _now: MonoTime) -> PreviewSubmitOutcome {
        let Some(settings) = self.state.settings().cloned() else {
            return PreviewSubmitOutcome::SkippedFailed;
        };
        if settings.paused {
            return PreviewSubmitOutcome::SkippedPaused;
        }
        let input = PreviewInput {
            batch: Some(batch),
            settings,
        };
        let result = self.slot.publish(input);
        match result {
            Ok(Some(_replaced)) => {
                self.stats.skipped_batches = self.stats.skipped_batches.saturating_add(1);
                PreviewSubmitOutcome::Replaced
            }
            Ok(None) => PreviewSubmitOutcome::Published,
            Err(SlotError::Closed) => PreviewSubmitOutcome::SkippedFailed,
            Err(error @ SlotError::ItemTooLarge { .. }) => {
                let failure = PreviewFailure::Slot { source: error };
                self.fail(failure);
                PreviewSubmitOutcome::Rejected
            }
        }
    }

    pub fn submit_settings(
        &mut self,
        settings: PreviewSettings,
        _now: MonoTime,
    ) -> Result<PreviewSubmitOutcome, PreviewFailure> {
        settings.validate()?;
        let input = PreviewInput {
            batch: None,
            settings: settings.clone(),
        };
        match self.slot.publish(input) {
            Ok(_) => {
                self.stats.paused = settings.paused;
                self.stats.applied_generation = settings.generation;
                self.stats.applied_settings = Some(settings.visualization());
                Ok(PreviewSubmitOutcome::Published)
            }
            Err(SlotError::Closed) => Ok(PreviewSubmitOutcome::SkippedFailed),
            Err(error @ SlotError::ItemTooLarge { .. }) => {
                let failure = PreviewFailure::Slot { source: error };
                self.fail(failure.clone());
                Err(failure)
            }
        }
    }

    pub fn worker_step(&mut self, now: MonoTime) -> PreviewWorkerOutput {
        if let Some(failure) = self.pending_failure.take() {
            return PreviewWorkerOutput::Failed(failure);
        }
        let work = self.slot.take();
        self.worker_step_inner(work, || now)
    }

    pub fn worker_step_with<F>(
        &mut self,
        work: Option<PreviewInput<R::Batch>>,
        clock: F,
    ) -> PreviewWorkerOutput
    where
        F: Fn() -> MonoTime,
    {
        if let Some(failure) = self.pending_failure.take() {
            return PreviewWorkerOutput::Failed(failure);
        }
        self.worker_step_inner(work, clock)
    }

    pub fn sync_skipped_batches(&mut self, skipped_batches: u64) {
        self.stats.skipped_batches = self.stats.skipped_batches.max(skipped_batches);
    }

    fn worker_step_inner<F>(
        &mut self,
        work: Option<PreviewInput<R::Batch>>,
        clock: F,
    ) -> PreviewWorkerOutput
    where
        F: Fn() -> MonoTime,
    {
        if let Some(work) = work {
            let changed = Some(work.settings.generation) != self.worker_generation;
            if changed {
                let controller =
                    match AutomaticDisplayController::new(work.settings.visualization()) {
                        Ok(controller) => controller,
                        Err(source) => {
                            let failure = PreviewFailure::DisplayPolicy { source };
                            return self.fail_and_return(failure);
                        }
                    };
                if let Err(failure) = self
                    .renderer
                    .configure_settings(self.geometry, work.settings.accumulation_ms)
                {
                    return self.fail_and_return(failure);
                }
                if let Err(failure) = self.renderer.reset() {
                    return self.fail_and_return(failure);
                }
                let applied = controller.applied();
                if let Err(failure) = self
                    .renderer
                    .configure_display(self.geometry, applied.accumulation_ms)
                {
                    return self.fail_and_return(failure);
                }
                self.dirty = false;
                self.worker_generation = Some(work.settings.generation);
                self.display_controller = Some(controller);
                self.cadence
                    .set_target_fps(work.settings.target_fps, clock());
                self.stats.accumulation_ms = applied.accumulation_ms;
                self.stats.display_policy = Some(applied);
            }
            match self.update_settings(work.settings.clone(), clock()) {
                Ok(PreviewWorkerOutput::Failed(failure)) => {
                    return PreviewWorkerOutput::Failed(failure);
                }
                Ok(_) => {}
                Err(failure) => return self.fail_and_return(failure),
            }
            let paused = work.settings.paused;
            let notify = changed || work.batch.is_none();
            if paused {
                return PreviewWorkerOutput::SettingsApplied {
                    generation: work.settings.generation,
                    paused,
                    clear_frame: true,
                    force_diagnostics: notify,
                    wake_session: notify,
                };
            }
            if let Some(batch) = work.batch {
                let started = clock();
                if let Some(applied) = self
                    .display_controller
                    .as_mut()
                    .and_then(|controller| controller.observe(batch.as_ref(), started))
                {
                    if let Err(failure) = self
                        .renderer
                        .configure_display(self.geometry, applied.accumulation_ms)
                    {
                        return self.fail_and_return(failure);
                    }
                    self.stats.accumulation_ms = applied.accumulation_ms;
                    self.stats.display_policy = Some(applied);
                }
                if let Err(failure) = self.renderer.update(batch.as_ref(), started) {
                    return self.fail_and_return(failure);
                }
                self.processing = self
                    .processing
                    .saturating_add(clock().saturating_duration_since(started));
                self.last_sensor_clock_us = batch.sensor_clock_us();
                self.dirty = true;
            }
            return PreviewWorkerOutput::BatchApplied {
                applied_generation: work.settings.generation,
                processing_ms: self.processing.as_secs_f64() * 1000.0,
                skipped_batches: self.stats.skipped_batches,
                force_diagnostics: notify,
                wake_session: notify,
            };
        }
        if self.dirty
            && !self.state.is_paused()
            && self.cadence.is_due(clock())
            && self.display_controller.is_some()
        {
            let started = clock();
            let sequence = self.stats.sequence.saturating_add(1);
            let rendered = match self.render_frame_parts(sequence) {
                Ok(rendered) => rendered,
                Err(failure) => return self.fail_and_return(failure),
            };
            let immediate = self.stats.sequence == 0;
            let interval_ns = self.cadence.interval().as_nanos().min(u128::from(u64::MAX)) as u64;
            let published_at = clock();
            let fps = self.cadence.published(published_at);
            self.processing = self
                .processing
                .saturating_add(clock().saturating_duration_since(started));
            self.stats.sequence = sequence;
            self.stats.fps = fps;
            self.stats.processing_ms = self.processing.as_secs_f64() * 1000.0;
            self.processing = Duration::ZERO;
            self.dirty = false;
            let display_adjustment = self
                .stats
                .display_policy
                .zip(self.stats.applied_settings.as_ref())
                .map(|(applied, settings)| applied.diagnostic_report(settings));
            return PreviewWorkerOutput::Frame(Box::new(RenderedPreviewFrame {
                packet: rendered.packet,
                info: FramePacketInfo {
                    sequence,
                    width: rendered.width,
                    height: rendered.height,
                    sensor_width: rendered.sensor_width,
                    sensor_height: rendered.sensor_height,
                    sensor_clock_us: rendered.sensor_clock_us,
                    pixel_bytes: rendered.pixel_bytes,
                    interval_ns,
                    immediate,
                    skipped_batches: self.stats.skipped_batches,
                    processing_ms: self.stats.processing_ms,
                    display_adjustment,
                },
            }));
        }
        PreviewWorkerOutput::Idle
    }

    fn render_frame_parts(&mut self, sequence: u64) -> Result<RenderedFrameParts, PreviewFailure> {
        let frame = self.renderer.render(sequence, self.last_sensor_clock_us)?;
        validate_frame(&frame, self.geometry)?;
        let width = frame.width();
        let height = frame.height();
        let sensor_width = frame.sensor_width();
        let sensor_height = frame.sensor_height();
        let sensor_clock_us = frame.sensor_clock_us();
        let pixel_bytes = frame.pixels().len();
        let packet =
            capture_protocol_core::encode_frame_packet(&capture_protocol_core::FramePacket {
                sequence,
                width,
                height,
                sensor_width,
                sensor_height,
                sensor_clock_us,
                pixels: frame.pixels(),
            })
            .map_err(R::frame_packet_failure)?;
        Ok(RenderedFrameParts {
            packet,
            width,
            height,
            sensor_width,
            sensor_height,
            sensor_clock_us,
            pixel_bytes,
        })
    }

    pub fn on_frame_replaced(&mut self) {
        self.stats.skipped_batches = self.stats.skipped_batches.saturating_add(1);
    }

    pub fn recover(
        &mut self,
        settings: PreviewSettings,
        now: MonoTime,
    ) -> Result<(), PreviewFailure> {
        if !matches!(self.state, PreviewState::Failed { .. }) {
            return Ok(());
        }
        settings.validate()?;
        self.state = if settings.paused {
            PreviewState::Paused { settings }
        } else {
            PreviewState::Live { settings }
        };
        self.worker_generation = None;
        self.dirty = false;
        self.cadence.clear_publication(now);
        self.stats.error = None;
        Ok(())
    }

    pub fn fail(&mut self, failure: PreviewFailure) {
        let generation = self
            .state
            .settings()
            .map_or(self.stats.applied_generation, |settings| {
                settings.generation
            });
        self.state = PreviewState::Failed {
            generation,
            failure: failure.clone(),
        };
        self.stats.error = Some(failure.message());
        self.stats.paused = false;
        self.slot.close();
    }

    fn fail_and_return(&mut self, failure: PreviewFailure) -> PreviewWorkerOutput {
        self.fail(failure.clone());
        PreviewWorkerOutput::Failed(failure)
    }

    pub fn close(&mut self) {
        self.slot.close();
    }

    pub fn fail_on_shutdown(&mut self, failure: PreviewFailure) {
        self.pending_failure = Some(failure);
    }

    pub fn next_generation(&mut self) -> u64 {
        self.next_generation = self.next_generation.saturating_add(1);
        self.next_generation
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewSubmitOutcome {
    Published,
    Replaced,
    SkippedPaused,
    SkippedFailed,
    Rejected,
}

pub fn validate_frame_contract(
    width: u32,
    height: u32,
    sensor_width: u32,
    sensor_height: u32,
    pixels: &[u8],
    sensor: SensorGeometry,
) -> Result<(), PreviewFailure> {
    let frame = SensorGeometry::new(width, height)
        .map_err(|source| PreviewFailure::FrameGeometry { source })?;
    if width > sensor.width()
        || height > sensor.height()
        || sensor_width != sensor.width()
        || sensor_height != sensor.height()
    {
        return Err(PreviewFailure::FrameExceedsSensor);
    }
    let expected = frame
        .pixel_count_usize()
        .map_err(|source| PreviewFailure::FrameGeometry { source })?;
    if pixels.len() != expected {
        return Err(PreviewFailure::FramePixelCount {
            expected,
            actual: pixels.len(),
        });
    }
    capture_protocol_core::validate_frame_pixels(pixels)
        .map_err(|source| PreviewFailure::FramePixels { source })?;
    Ok(())
}

fn validate_frame<F: PreviewFrameView + ?Sized>(
    frame: &F,
    sensor: SensorGeometry,
) -> Result<(), PreviewFailure> {
    validate_frame_contract(
        frame.width(),
        frame.height(),
        frame.sensor_width(),
        frame.sensor_height(),
        frame.pixels(),
        sensor,
    )
}

pub struct PreviewCore;

impl PreviewCore {
    pub fn transition_legal(from: PreviewLifecycleState, to: PreviewLifecycleState) -> bool {
        preview_transition_legal(from, to)
    }

    pub fn submit_outcome<T: PreviewSlotItem>(
        result: &Result<Option<T>, SlotError>,
    ) -> PreviewSubmitOutcome {
        match result {
            Ok(Some(replaced)) if replaced.carries_batch() => PreviewSubmitOutcome::Replaced,
            Ok(_) => PreviewSubmitOutcome::Published,
            Err(SlotError::Closed) => PreviewSubmitOutcome::SkippedFailed,
            Err(SlotError::ItemTooLarge { .. }) => PreviewSubmitOutcome::Rejected,
        }
    }

    pub fn submit_failure<T: PreviewSlotItem>(
        result: &Result<Option<T>, SlotError>,
    ) -> Option<PreviewFailure> {
        match result {
            Ok(_) => None,
            Err(error) => Some(PreviewFailure::Slot {
                source: error.clone(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FrameImage, PreviewBackend, PreviewBackendError, PreviewFailure, PreviewFailureKind,
        PreviewPipeline, PreviewRenderer, PreviewSettings, PreviewState, PreviewSubmitOutcome,
        PreviewWorkerOutput, ReplaceLatestSlot,
    };
    use crate::category::FailureCategory;
    use crate::config::ConfigurationError;
    use crate::display_policy::DisplayPolicyError;
    use crate::ports::CapturedBatch;
    use crate::time::MonoTime;
    use native_stream_types::{NativeEvent, SensorGeometry, SensorGeometryError};
    use std::sync::Arc;

    struct TestRenderer;

    impl PreviewRenderer for TestRenderer {
        fn configure(
            &mut self,
            _geometry: SensorGeometry,
            _accumulation_ms: u32,
        ) -> Result<(), PreviewFailure> {
            Ok(())
        }

        fn reset(&mut self) -> Result<(), PreviewFailure> {
            Ok(())
        }

        fn update(&mut self, _batch: &CapturedBatch, _now: MonoTime) -> Result<(), PreviewFailure> {
            Ok(())
        }

        fn render(
            &mut self,
            _sequence: u64,
            sensor_clock_us: u64,
        ) -> Result<FrameImage, PreviewFailure> {
            Ok(FrameImage {
                width: 2,
                height: 2,
                sensor_width: 2,
                sensor_height: 2,
                sensor_clock_us,
                pixels: vec![0; 4],
            })
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
    #[error("backend source leaf")]
    struct BackendSource;

    fn assert_send_sync_static<T: Send + Sync + 'static>() {}

    #[test]
    fn preview_failures_preserve_typed_sources_and_kinds() {
        assert_send_sync_static::<PreviewFailure>();
        assert_send_sync_static::<PreviewBackendError>();

        let invalid = PreviewSettings {
            accumulation_ms: 0,
            ..PreviewSettings::default()
        };
        let settings = invalid.validate().expect_err("invalid settings");
        assert_eq!(settings.kind(), PreviewFailureKind::Settings);
        assert_eq!(settings.category(), FailureCategory::PreviewSettings);
        assert_eq!(
            std::error::Error::source(&settings)
                .and_then(|source| source.downcast_ref::<ConfigurationError>()),
            Some(&ConfigurationError::AccumulationMsOutOfRange { actual: 0 })
        );
        assert!(settings.message().contains("accumulation"));

        let sensor = SensorGeometry::new(2, 2).expect("sensor geometry");
        let geometry_failure =
            super::validate_frame_contract(0, 2, 2, 2, &[], sensor).expect_err("zero width");
        assert_eq!(geometry_failure.kind(), PreviewFailureKind::Frame);
        assert!(matches!(
            &geometry_failure,
            PreviewFailure::FrameGeometry {
                source: SensorGeometryError::ZeroDimension { .. }
            }
        ));
        let mismatch = super::validate_frame_contract(2, 2, 2, 2, &[0; 3], sensor)
            .expect_err("pixel mismatch");
        assert_eq!(
            mismatch,
            PreviewFailure::FramePixelCount {
                expected: 4,
                actual: 3,
            }
        );
        let pixels = super::validate_frame_contract(2, 2, 2, 2, &[0, 1, 2, 3], sensor)
            .expect_err("invalid pixel");
        assert_eq!(pixels.kind(), PreviewFailureKind::Frame);
        assert!(matches!(
            &pixels,
            PreviewFailure::FramePixels {
                source: capture_protocol_core::ProtocolError::InvalidFramePixels
            }
        ));

        let packet = <TestRenderer as PreviewBackend>::frame_packet_failure(
            capture_protocol_core::ProtocolError::TooLarge,
        );
        assert_eq!(packet.kind(), PreviewFailureKind::Protocol);
        assert_eq!(
            std::error::Error::source(&packet)
                .and_then(|source| source.downcast_ref::<capture_protocol_core::ProtocolError>()),
            Some(&capture_protocol_core::ProtocolError::TooLarge)
        );

        let backend = PreviewFailure::backend(PreviewFailureKind::Update, BackendSource);
        assert_eq!(backend.kind(), PreviewFailureKind::Update);
        assert_eq!(backend.category(), FailureCategory::PreviewUpdate);
        assert!(backend.message().contains("backend source leaf"));
        let wrapper = std::error::Error::source(&backend).expect("backend wrapper source");
        assert_eq!(
            std::error::Error::source(wrapper)
                .and_then(|source| source.downcast_ref::<BackendSource>()),
            Some(&BackendSource)
        );
        let compatibility = PreviewFailure::new(PreviewFailureKind::Init, "compat message");
        assert_eq!(compatibility.kind(), PreviewFailureKind::Init);
        assert!(compatibility.message().contains("compat message"));
    }

    #[test]
    fn preview_slot_rejection_and_transition_failures_are_typed() {
        let geometry = SensorGeometry::new(2, 2).expect("sensor geometry");
        let mut pipeline = PreviewPipeline::new(
            geometry,
            PreviewSettings::default(),
            TestRenderer,
            MonoTime::ZERO,
        )
        .expect("preview pipeline");
        *pipeline.slot_mut() = ReplaceLatestSlot::new(0);
        let batch = Arc::new(CapturedBatch {
            events: vec![NativeEvent {
                t_us: 1,
                x: 0,
                y: 0,
                on: true,
            }],
            triggers: Vec::new(),
            sensor_clock_us: 1,
            received_monotonic_ns: 1,
            health: None,
        });
        let bytes = std::mem::size_of::<super::PreviewInput<CapturedBatch>>()
            .saturating_add(batch.retained_bytes());
        assert_eq!(
            pipeline.submit_batch(batch, MonoTime::ZERO),
            PreviewSubmitOutcome::Rejected
        );
        match pipeline.state() {
            PreviewState::Failed { failure, .. } => {
                assert_eq!(
                    failure,
                    &PreviewFailure::Slot {
                        source: super::SlotError::ItemTooLarge { bytes, limit: 0 }
                    }
                );
                assert_eq!(failure.kind(), PreviewFailureKind::Slot);
                assert_eq!(
                    std::error::Error::source(failure)
                        .and_then(|source| source.downcast_ref::<super::SlotError>()),
                    Some(&super::SlotError::ItemTooLarge { bytes, limit: 0 })
                );
            }
            other => std::panic::panic_any(format!("expected failed preview state, got {other:?}")),
        }
        let transition = pipeline
            .update_settings(
                PreviewSettings {
                    paused: true,
                    ..PreviewSettings::default()
                },
                MonoTime::ZERO,
            )
            .expect("legal return shape");
        assert!(matches!(
            transition,
            PreviewWorkerOutput::Failed(PreviewFailure::IllegalTransition { .. })
        ));
    }

    #[test]
    fn preview_display_policy_failure_preserves_display_policy_source() {
        let geometry = SensorGeometry::new(2, 2).expect("sensor geometry");
        let mut pipeline = PreviewPipeline::new(
            geometry,
            PreviewSettings::default(),
            TestRenderer,
            MonoTime::ZERO,
        )
        .expect("preview pipeline");
        let output = pipeline.worker_step_with(
            Some(super::PreviewInput::<CapturedBatch> {
                batch: None,
                settings: PreviewSettings {
                    accumulation_ms: 0,
                    ..PreviewSettings::default()
                },
            }),
            || MonoTime::ZERO,
        );
        match output {
            PreviewWorkerOutput::Failed(failure) => {
                assert_eq!(
                    failure,
                    PreviewFailure::DisplayPolicy {
                        source: DisplayPolicyError::InvalidSettings(Box::new(
                            ConfigurationError::AccumulationMsOutOfRange { actual: 0 }
                        ))
                    }
                );
                assert_eq!(failure.kind(), PreviewFailureKind::Settings);
                assert!(
                    std::error::Error::source(&failure)
                        .and_then(|source| source.downcast_ref::<DisplayPolicyError>())
                        .is_some()
                );
            }
            other => {
                std::panic::panic_any(format!("expected display policy failure, got {other:?}"))
            }
        }
    }
}
