use std::{
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use crate::diagnostic_category::DiagnosticCategory;
use capture_protocol_core::wire;
use native_acquisition::{
    DisplayCadenceCore, MonoTime, PREVIEW_SLOT_BYTES_LIMIT, PreviewBackend, PreviewCore,
    PreviewFailure, PreviewFailureKind, PreviewPipeline, PreviewStats, PreviewSubmitOutcome,
    PreviewWorkerOutput, RenderedPreviewFrame, ReplaceLatestSlot, RetainedBytes, SlotError,
};
use native_preview::{LatestSlotCounters, NativePreview, NativePreviewFrame, PreviewFrameBuffer};
use native_stream_types::{NativeBatch, SensorGeometry};

use super::{
    output::{OutputBus, publish_error},
    state::StreamStats,
};

pub(super) use native_acquisition::PreviewSettings;

fn monotonic_nanoseconds(origin: Instant, now: Instant) -> u64 {
    now.checked_duration_since(origin)
        .map(|duration| u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[derive(Debug)]
pub(crate) struct DisplayCadence {
    core: DisplayCadenceCore,
    origin: Instant,
}

impl DisplayCadence {
    fn monotonic_at(&self, now: Instant) -> MonoTime {
        MonoTime::from_nanoseconds(monotonic_nanoseconds(self.origin, now))
    }

    pub(super) fn new(target_fps: u16, now: Instant) -> Self {
        Self {
            core: DisplayCadenceCore::new(target_fps, MonoTime::ZERO),
            origin: now,
        }
    }

    pub(super) fn set_target_fps(&mut self, target_fps: u16, now: Instant) {
        let now = self.monotonic_at(now);
        self.core.set_target_fps(target_fps, now);
    }

    #[cfg(test)]
    pub(super) fn clear_publication(&mut self, now: Instant) {
        let now = self.monotonic_at(now);
        self.core.clear_publication(now);
    }

    pub(super) fn deadline(&self) -> Instant {
        let duration = self
            .core
            .deadline()
            .saturating_duration_since(MonoTime::ZERO);
        self.origin.checked_add(duration).unwrap_or(self.origin)
    }

    #[cfg(test)]
    pub(super) fn is_due(&self, now: Instant) -> bool {
        self.core.is_due(self.monotonic_at(now))
    }

    pub(super) fn published(&mut self, now: Instant) -> f64 {
        self.core.published(self.monotonic_at(now))
    }
}

struct MonotonicClock {
    origin: Instant,
}

impl MonotonicClock {
    fn new(origin: Instant) -> Self {
        Self { origin }
    }

    fn mono_at(&self, now: Instant) -> MonoTime {
        MonoTime::from_nanoseconds(monotonic_nanoseconds(self.origin, now))
    }

    fn now(&self) -> MonoTime {
        self.mono_at(Instant::now())
    }

    fn instant_at(&self, time: MonoTime) -> Instant {
        let duration = time.saturating_duration_since(MonoTime::ZERO);
        self.origin.checked_add(duration).unwrap_or(self.origin)
    }
}

#[derive(Clone)]
pub(super) struct PreviewInput {
    pub(super) batch: Option<Arc<NativeBatch>>,
    pub(super) settings: PreviewSettings,
}

impl RetainedBytes for PreviewInput {
    fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>().saturating_add(
            self.batch
                .as_ref()
                .map_or(0, |batch| batch.retained_bytes()),
        )
    }
}

impl native_acquisition::PreviewSlotItem for PreviewInput {
    fn carries_batch(&self) -> bool {
        self.batch.is_some()
    }
}

impl PreviewInput {
    fn into_core(self) -> native_acquisition::PreviewInput<NativeBatch> {
        native_acquisition::PreviewInput {
            batch: self.batch,
            settings: self.settings,
        }
    }
}

struct SlotState<T: RetainedBytes> {
    slot: ReplaceLatestSlot<T>,
    waiting_consumers: usize,
}

pub(super) struct LatestSlot<T: RetainedBytes> {
    state: Mutex<SlotState<T>>,
    changed: Condvar,
}

impl<T: RetainedBytes> Default for LatestSlot<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: RetainedBytes> LatestSlot<T> {
    pub(super) fn new() -> Self {
        Self {
            state: Mutex::new(SlotState {
                slot: ReplaceLatestSlot::new(PREVIEW_SLOT_BYTES_LIMIT),
                waiting_consumers: 0,
            }),
            changed: Condvar::new(),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, SlotState<T>> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(super) fn publish(&self, item: T) -> Result<Option<T>, SlotError> {
        let mut state = self.lock_state();
        let result = state.slot.publish(item);
        if result.is_ok() {
            self.changed.notify_one();
        }
        result
    }

    #[cfg(test)]
    pub(super) fn take(&self) -> Option<T> {
        let item = self.lock_state().slot.take();
        if item.is_some() {
            self.changed.notify_all();
        }
        item
    }

    pub(super) fn wait_take(&self) -> Option<T> {
        let mut state = self.lock_state();
        state.waiting_consumers = state.waiting_consumers.saturating_add(1);
        self.changed.notify_all();
        loop {
            if let Some(item) = state.slot.take() {
                state.waiting_consumers = state.waiting_consumers.saturating_sub(1);
                self.changed.notify_all();
                return Some(item);
            }
            if state.slot.is_closed() {
                state.waiting_consumers = state.waiting_consumers.saturating_sub(1);
                self.changed.notify_all();
                return None;
            }
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    pub(super) fn wait_take_timeout(&self, timeout: Duration) -> Option<T> {
        let mut state = self.lock_state();
        state.waiting_consumers = state.waiting_consumers.saturating_add(1);
        self.changed.notify_all();
        let (mut state, _) = self
            .changed
            .wait_timeout_while(state, timeout, |state| {
                !state.slot.has_pending() && !state.slot.is_closed()
            })
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.waiting_consumers = state.waiting_consumers.saturating_sub(1);
        let item = state.slot.take();
        self.changed.notify_all();
        item
    }

    pub(super) fn close(&self) {
        self.lock_state().slot.close();
        self.changed.notify_all();
    }

    pub(super) fn counters(&self) -> LatestSlotCounters {
        let state = self.lock_state();
        let counters = state.slot.counters();
        LatestSlotCounters {
            publications: counters.publications,
            replacements: counters.replacements,
            takes: counters.takes,
            pending_items: counters.pending_items,
            pending_bytes: counters.pending_bytes,
            waiting_consumers: state.waiting_consumers,
            closed: counters.closed,
        }
    }
}

pub(super) struct NativePreviewBackend {
    preview: NativePreview,
    frame_buffer: PreviewFrameBuffer,
}

impl NativePreviewBackend {
    pub(super) fn new(
        geometry: SensorGeometry,
        accumulation_ms: u32,
    ) -> Result<Self, PreviewFailure> {
        let preview =
            NativePreview::new_full_resolution(geometry.width(), geometry.height(), accumulation_ms)
                .map_err(|error| {
                    PreviewFailure::new(
                        PreviewFailureKind::Init,
                        format!("native preview could not initialize: {error}"),
                    )
                })?;
        Ok(Self {
            preview,
            frame_buffer: PreviewFrameBuffer::new(),
        })
    }
}

impl PreviewBackend for NativePreviewBackend {
    type Batch = NativeBatch;
    type Frame<'a> = &'a NativePreviewFrame
    where
        Self: 'a;

    fn configure_settings(
        &mut self,
        _geometry: SensorGeometry,
        accumulation_ms: u32,
    ) -> Result<(), PreviewFailure> {
        self.preview
            .set_accumulation_ms(accumulation_ms)
            .map_err(|error| {
                PreviewFailure::new(
                    PreviewFailureKind::Settings,
                    format!("native preview settings failed: {error}"),
                )
            })
    }

    fn reset(&mut self) -> Result<(), PreviewFailure> {
        self.preview.reset().map_err(|error| {
            PreviewFailure::new(
                PreviewFailureKind::Settings,
                format!("native preview reset failed: {error}"),
            )
        })
    }

    fn configure_display(
        &mut self,
        _geometry: SensorGeometry,
        accumulation_ms: u32,
    ) -> Result<(), PreviewFailure> {
        self.preview
            .set_accumulation_ms(accumulation_ms)
            .map_err(|error| PreviewFailure::new(PreviewFailureKind::Settings, error.to_string()))
    }

    fn update(&mut self, batch: &NativeBatch, _now: MonoTime) -> Result<(), PreviewFailure> {
        self.preview.update(batch).map_err(|error| {
            PreviewFailure::new(
                PreviewFailureKind::Update,
                format!("native preview update failed: {error}"),
            )
        })
    }

    fn render<'a>(
        &'a mut self,
        _sequence: u64,
        _sensor_clock_us: u64,
    ) -> Result<Self::Frame<'a>, PreviewFailure> {
        let Self {
            preview,
            frame_buffer,
        } = &mut *self;
        preview.render_into(frame_buffer).map_err(|error| {
            PreviewFailure::new(
                PreviewFailureKind::Frame,
                format!("native preview frame failed: {error}"),
            )
        })
    }

    fn frame_packet_failure(error: &str) -> PreviewFailure {
        PreviewFailure::new(
            PreviewFailureKind::Protocol,
            format!("preview produced a frame outside the capture protocol bounds: {error}"),
        )
    }
}

fn preview_failure_category(failure: &PreviewFailure) -> DiagnosticCategory {
    DiagnosticCategory::from_wire(failure.category().as_str())
}

pub(super) fn fail_preview(
    input: &LatestSlot<PreviewInput>,
    stats: &Mutex<StreamStats>,
    bus: &OutputBus,
    category: DiagnosticCategory,
    message: String,
) {
    stats
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .preview
        .error = Some(message.clone());
    input.close();
    publish_error(bus, category, &message);
    bus.wake_session();
}

fn fail_preview_from_failure(
    input: &LatestSlot<PreviewInput>,
    stats: &Mutex<StreamStats>,
    bus: &OutputBus,
    failure: PreviewFailure,
) {
    let category = preview_failure_category(&failure);
    fail_preview(input, stats, bus, category, failure.message);
}

fn sync_preview_application_stats(core: &PreviewStats, stats: &Mutex<StreamStats>) {
    let mut status = stats
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    status.preview.paused = core.paused;
    status.preview.applied_generation = core.applied_generation;
    status.preview.applied_settings = core.applied_settings.clone();
    status.preview.accumulation_ms = core.accumulation_ms;
    status.preview.display_policy = core.display_policy;
    status.preview.error = core.error.clone();
}

fn sync_preview_failure_stats(core: &PreviewStats, stats: &Mutex<StreamStats>) {
    let mut status = stats
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    status.preview.applied_generation = core.applied_generation;
    status.preview.applied_settings = core.applied_settings.clone();
    status.preview.accumulation_ms = core.accumulation_ms;
    status.preview.display_policy = core.display_policy;
    status.preview.error = core.error.clone();
}

fn sync_preview_skipped_batches(
    pipeline: &mut PreviewPipeline<NativePreviewBackend>,
    stats: &Mutex<StreamStats>,
) {
    let skipped = stats
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .preview
        .skipped_batches;
    pipeline.sync_skipped_batches(skipped);
}

fn handle_preview_output(
    pipeline: &mut PreviewPipeline<NativePreviewBackend>,
    input: &LatestSlot<PreviewInput>,
    stats: &Mutex<StreamStats>,
    bus: &OutputBus,
    output: PreviewWorkerOutput,
) -> bool {
    match output {
        PreviewWorkerOutput::Idle => true,
        PreviewWorkerOutput::SettingsApplied {
            clear_frame,
            force_diagnostics,
            wake_session,
            ..
        } => {
            sync_preview_application_stats(pipeline.stats(), stats);
            if clear_frame {
                bus.clear_frame();
            }
            if force_diagnostics {
                bus.force_diagnostics();
            }
            if wake_session {
                bus.wake_session();
            }
            true
        }
        PreviewWorkerOutput::BatchApplied {
            force_diagnostics,
            wake_session,
            ..
        } => {
            sync_preview_application_stats(pipeline.stats(), stats);
            if force_diagnostics {
                bus.force_diagnostics();
            }
            if wake_session {
                bus.wake_session();
            }
            true
        }
        PreviewWorkerOutput::Frame(frame) => {
            let RenderedPreviewFrame { packet, .. } = *frame;
            let replaced = bus.publish_frame(packet);
            if replaced {
                pipeline.on_frame_replaced();
            }
            let core = pipeline.stats();
            {
                let mut status = stats
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                status.preview.sequence = core.sequence;
                status.preview.fps = core.fps;
                status.preview.processing_ms = core.processing_ms;
                if replaced {
                    status.preview.skipped_batches =
                        status.preview.skipped_batches.saturating_add(1);
                }
            }
            bus.request_diagnostics();
            true
        }
        PreviewWorkerOutput::Failed(failure) => {
            sync_preview_failure_stats(pipeline.stats(), stats);
            fail_preview_from_failure(input, stats, bus, failure);
            false
        }
    }
}

pub(super) fn preview_worker(
    input: Arc<LatestSlot<PreviewInput>>,
    geometry: SensorGeometry,
    initial_accumulation_ms: u32,
    initial_target_fps: u16,
    stats: Arc<Mutex<StreamStats>>,
    bus: Arc<OutputBus>,
) {
    let backend = match NativePreviewBackend::new(geometry, initial_accumulation_ms) {
        Ok(backend) => backend,
        Err(failure) => {
            fail_preview_from_failure(&input, &stats, &bus, failure);
            return;
        }
    };
    let initial_settings = PreviewSettings {
        accumulation_ms: initial_accumulation_ms,
        target_fps: initial_target_fps,
        paused: false,
        generation: 0,
        display_mode: wire::DisplayMode::Manual,
        display_preset: wire::DisplayPreset::Balanced,
    };
    let origin = Instant::now();
    let clock = MonotonicClock::new(origin);
    let mut pipeline: PreviewPipeline<NativePreviewBackend> =
        match PreviewPipeline::new(geometry, initial_settings, backend, MonoTime::ZERO) {
            Ok(pipeline) => pipeline,
            Err(failure) => {
                fail_preview_from_failure(&input, &stats, &bus, failure);
                return;
            }
        };
    loop {
        let work = match pipeline.worker_deadline() {
            Some(deadline) => {
                let timeout = clock
                    .instant_at(deadline)
                    .saturating_duration_since(Instant::now());
                input.wait_take_timeout(timeout)
            }
            None => input.wait_take(),
        };
        if work.is_none() && input.counters().closed {
            break;
        }
        match work {
            Some(work) => {
                sync_preview_skipped_batches(&mut pipeline, &stats);
                let output = pipeline.worker_step_with(Some(work.into_core()), || clock.now());
                if !handle_preview_output(&mut pipeline, &input, &stats, &bus, output) {
                    return;
                }
                sync_preview_skipped_batches(&mut pipeline, &stats);
                let output = pipeline.worker_step_with(None, || clock.now());
                if !handle_preview_output(&mut pipeline, &input, &stats, &bus, output) {
                    return;
                }
            }
            None => {
                sync_preview_skipped_batches(&mut pipeline, &stats);
                let output = pipeline.worker_step_with(None, || clock.now());
                if !handle_preview_output(&mut pipeline, &input, &stats, &bus, output) {
                    return;
                }
            }
        }
    }
}

pub(super) fn update_preview_slot(
    slot: &LatestSlot<PreviewInput>,
    stats: &Arc<Mutex<StreamStats>>,
    bus: &Arc<OutputBus>,
    settings: &PreviewSettings,
    batch: Option<Arc<NativeBatch>>,
) {
    let input = PreviewInput {
        batch,
        settings: settings.clone(),
    };
    let result = slot.publish(input);
    if matches!(
        PreviewCore::submit_outcome(&result),
        PreviewSubmitOutcome::Replaced
    ) {
        stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .preview
            .skipped_batches += 1;
        bus.request_diagnostics();
    }
}
