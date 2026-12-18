use std::{
    cell::Cell,
    error::Error,
    fmt,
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
    mutex_poison::{
        MutexPoison, MutexScope, wait_recovering, wait_timeout_while_recovering,
    },
    output::{OutputBus, publish_error},
    state::{
        StreamStats, lock_stream_stats, lock_stream_stats_observable, publish_lock_poison,
    },
};

pub(super) use native_acquisition::PreviewSettings;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PreviewClockError {
    BeforeOrigin,
    NanosecondsOverflow,
    InstantOverflow,
}

impl fmt::Display for PreviewClockError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BeforeOrigin => formatter.write_str("monotonic clock moved before its origin"),
            Self::NanosecondsOverflow => {
                formatter.write_str("monotonic duration exceeds u64 nanosecond range")
            }
            Self::InstantOverflow => {
                formatter.write_str("monotonic deadline exceeds Instant range")
            }
        }
    }
}

impl Error for PreviewClockError {}

impl PreviewClockError {
    pub(super) const fn boundary_nanoseconds(self) -> u64 {
        match self {
            Self::BeforeOrigin | Self::InstantOverflow => 0,
            Self::NanosecondsOverflow => u64::MAX,
        }
    }

    fn boundary_mono_time(self) -> MonoTime {
        MonoTime::from_nanoseconds(self.boundary_nanoseconds())
    }

    pub(super) fn boundary_instant(origin: Instant) -> Instant {
        origin
    }
}

pub(super) fn duration_nanoseconds(duration: Duration) -> Result<u64, PreviewClockError> {
    match u64::try_from(duration.as_nanos()) {
        Ok(nanoseconds) => Ok(nanoseconds),
        Err(_) => Err(PreviewClockError::NanosecondsOverflow),
    }
}

pub(super) fn monotonic_nanoseconds(
    origin: Instant,
    now: Instant,
) -> Result<u64, PreviewClockError> {
    let duration = now
        .checked_duration_since(origin)
        .ok_or(PreviewClockError::BeforeOrigin)?;
    duration_nanoseconds(duration)
}

pub(super) fn instant_after_duration(
    origin: Instant,
    duration: Duration,
) -> Result<Instant, PreviewClockError> {
    origin
        .checked_add(duration)
        .ok_or(PreviewClockError::InstantOverflow)
}

fn mono_instant(origin: Instant, time: MonoTime) -> Result<Instant, PreviewClockError> {
    instant_after_duration(
        origin,
        time.saturating_duration_since(MonoTime::ZERO),
    )
}

fn preview_clock_failure(error: PreviewClockError) -> PreviewFailure {
    PreviewFailure::backend(PreviewFailureKind::Update, error)
}

fn preview_poison_failure(poison: MutexPoison) -> PreviewFailure {
    PreviewFailure::backend(PreviewFailureKind::Update, poison)
}

fn preview_slot_failure(error: SlotError) -> PreviewFailure {
    PreviewFailure::Slot { source: error }
}

#[derive(Debug)]
pub(crate) struct DisplayCadence {
    core: DisplayCadenceCore,
    origin: Instant,
}

impl DisplayCadence {
    fn monotonic_at(&self, now: Instant) -> MonoTime {
        match monotonic_nanoseconds(self.origin, now) {
            Ok(nanoseconds) => MonoTime::from_nanoseconds(nanoseconds),
            Err(error) => error.boundary_mono_time(),
        }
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
        match instant_after_duration(self.origin, duration) {
            Ok(deadline) => deadline,
            Err(_) => PreviewClockError::boundary_instant(self.origin),
        }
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
    failure: Cell<Option<PreviewClockError>>,
}

impl MonotonicClock {
    fn new(origin: Instant) -> Self {
        Self {
            origin,
            failure: Cell::new(None),
        }
    }

    fn record_failure(&self, error: PreviewClockError) {
        if self.failure.get().is_none() {
            self.failure.set(Some(error));
        }
    }

    fn mono_at(&self, now: Instant) -> MonoTime {
        match monotonic_nanoseconds(self.origin, now) {
            Ok(nanoseconds) => MonoTime::from_nanoseconds(nanoseconds),
            Err(error) => {
                self.record_failure(error);
                error.boundary_mono_time()
            }
        }
    }

    fn now(&self) -> MonoTime {
        self.mono_at(Instant::now())
    }

    fn instant_at(&self, time: MonoTime) -> Result<Instant, PreviewClockError> {
        match mono_instant(self.origin, time) {
            Ok(instant) => Ok(instant),
            Err(error) => {
                self.record_failure(error);
                Err(error)
            }
        }
    }

    fn take_failure(&self) -> Option<PreviewClockError> {
        self.failure.take()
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
    poison: Option<MutexPoison>,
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
        Self::with_max_bytes(PREVIEW_SLOT_BYTES_LIMIT)
    }

    fn with_max_bytes(max_bytes: usize) -> Self {
        Self {
            state: Mutex::new(SlotState {
                slot: ReplaceLatestSlot::new(max_bytes),
                waiting_consumers: 0,
                poison: None,
            }),
            changed: Condvar::new(),
        }
    }

    #[cfg(test)]
    pub(super) fn with_test_limit(max_bytes: usize) -> Self {
        Self::with_max_bytes(max_bytes)
    }

    #[cfg(test)]
    pub(super) fn poison_for_test(&self) -> bool {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let guard = match self.state.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            std::hint::black_box(&guard);
            std::panic::panic_any("intentional preview slot poison");
        }));
        outcome.is_err()
    }

    fn lock_state(&self) -> MutexGuard<'_, SlotState<T>> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                let mut guard = poisoned.into_inner();
                self.state.clear_poison();
                guard.slot.close();
                if guard.poison.is_none() {
                    guard.poison = Some(MutexPoison::new(MutexScope::PreviewSlot));
                }
                self.changed.notify_all();
                guard
            }
        }
    }

    fn take_poison(&self) -> Option<MutexPoison> {
        self.lock_state().poison.take()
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
            let (next_state, poison) = wait_recovering(
                &self.state,
                &self.changed,
                state,
                MutexScope::PreviewSlot,
            );
            state = next_state;
            if let Some(poison) = poison {
                state.slot.close();
                if state.poison.is_none() {
                    state.poison = Some(poison);
                }
            }
        }
    }

    pub(super) fn wait_take_timeout(&self, timeout: Duration) -> Option<T> {
        let mut state = self.lock_state();
        state.waiting_consumers = state.waiting_consumers.saturating_add(1);
        self.changed.notify_all();
        let (mut state, _, poison) = wait_timeout_while_recovering(
            &self.state,
            &self.changed,
            state,
            timeout,
            |state| !state.slot.has_pending() && !state.slot.is_closed(),
            MutexScope::PreviewSlot,
        );
        if let Some(poison) = poison {
            state.slot.close();
            if state.poison.is_none() {
                state.poison = Some(poison);
            }
        }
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
        let preview = NativePreview::new_full_resolution(
            geometry.width(),
            geometry.height(),
            accumulation_ms,
        )
        .map_err(|source| PreviewFailure::backend(PreviewFailureKind::Init, source))?;
        Ok(Self {
            preview,
            frame_buffer: PreviewFrameBuffer::new(),
        })
    }
}

impl PreviewBackend for NativePreviewBackend {
    type Batch = NativeBatch;
    type Frame<'a>
        = &'a NativePreviewFrame
    where
        Self: 'a;

    fn configure_settings(
        &mut self,
        _geometry: SensorGeometry,
        accumulation_ms: u32,
    ) -> Result<(), PreviewFailure> {
        self.preview
            .set_accumulation_ms(accumulation_ms)
            .map_err(|source| PreviewFailure::backend(PreviewFailureKind::Settings, source))
    }

    fn reset(&mut self) -> Result<(), PreviewFailure> {
        self.preview
            .reset()
            .map_err(|source| PreviewFailure::backend(PreviewFailureKind::Settings, source))
    }

    fn configure_display(
        &mut self,
        _geometry: SensorGeometry,
        accumulation_ms: u32,
    ) -> Result<(), PreviewFailure> {
        self.preview
            .set_accumulation_ms(accumulation_ms)
            .map_err(|source| PreviewFailure::backend(PreviewFailureKind::Settings, source))
    }

    fn update(&mut self, batch: &NativeBatch, _now: MonoTime) -> Result<(), PreviewFailure> {
        self.preview
            .update(batch)
            .map_err(|source| PreviewFailure::backend(PreviewFailureKind::Update, source))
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
        preview
            .render_into(frame_buffer)
            .map_err(|source| PreviewFailure::backend(PreviewFailureKind::Frame, source))
    }
}

fn preview_failure_category(failure: &PreviewFailure) -> DiagnosticCategory {
    DiagnosticCategory::from_wire(failure.category().as_str())
}

fn latch_preview_failure(
    input: &LatestSlot<PreviewInput>,
    stats: &Mutex<StreamStats>,
    bus: &OutputBus,
    failure: PreviewFailure,
) {
    let category = preview_failure_category(&failure);
    let message = failure.message();
    let poison = {
        let (mut status, poison) =
            lock_stream_stats_observable(stats, MutexScope::PreviewStats);
        status.preview.error = Some(message.clone());
        status.preview.failure = Some(failure);
        poison
    };
    input.close();
    publish_error(bus, category, &message);
    bus.wake_session();
    if let Some(poison) = poison {
        publish_lock_poison(bus, &poison);
    }
}

fn fail_preview_from_failure(
    input: &LatestSlot<PreviewInput>,
    stats: &Mutex<StreamStats>,
    bus: &OutputBus,
    failure: PreviewFailure,
) {
    latch_preview_failure(input, stats, bus, failure);
}

pub(super) fn fail_preview_poison(
    input: &LatestSlot<PreviewInput>,
    stats: &Mutex<StreamStats>,
    bus: &OutputBus,
    poison: MutexPoison,
) {
    {
        let mut status = lock_stream_stats(stats, MutexScope::PreviewStats);
        status.preview.lock_failure = Some(poison.clone());
    }
    fail_preview_from_failure(input, stats, bus, preview_poison_failure(poison));
}

fn sync_preview_application_stats(
    core: &PreviewStats,
    stats: &Mutex<StreamStats>,
) -> Option<MutexPoison> {
    let (mut status, poison) =
        lock_stream_stats_observable(stats, MutexScope::PreviewStats);
    status.preview.paused = core.paused;
    status.preview.applied_generation = core.applied_generation;
    status.preview.applied_settings = core.applied_settings.clone();
    status.preview.accumulation_ms = core.accumulation_ms;
    status.preview.display_policy = core.display_policy;
    status.preview.error = core.error.clone();
    if core.error.is_none() {
        status.preview.failure = None;
    }
    poison
}

fn sync_preview_failure_stats(core: &PreviewStats, stats: &Mutex<StreamStats>) {
    let mut status = lock_stream_stats(stats, MutexScope::PreviewStats);
    status.preview.applied_generation = core.applied_generation;
    status.preview.applied_settings = core.applied_settings.clone();
    status.preview.accumulation_ms = core.accumulation_ms;
    status.preview.display_policy = core.display_policy;
    status.preview.error = core.error.clone();
}

fn sync_preview_skipped_batches(
    pipeline: &mut PreviewPipeline<NativePreviewBackend>,
    stats: &Mutex<StreamStats>,
) -> Option<MutexPoison> {
    let (status, poison) =
        lock_stream_stats_observable(stats, MutexScope::PreviewStats);
    let skipped = status.preview.skipped_batches;
    drop(status);
    pipeline.sync_skipped_batches(skipped);
    poison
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
            if let Some(poison) = sync_preview_application_stats(pipeline.stats(), stats) {
                fail_preview_poison(input, stats, bus, poison);
                return false;
            }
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
            if let Some(poison) = sync_preview_application_stats(pipeline.stats(), stats) {
                fail_preview_poison(input, stats, bus, poison);
                return false;
            }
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
            let poison = {
                let (mut status, poison) =
                    lock_stream_stats_observable(stats, MutexScope::PreviewStats);
                status.preview.sequence = core.sequence;
                status.preview.fps = core.fps;
                status.preview.processing_ms = core.processing_ms;
                if replaced {
                    status.preview.skipped_batches =
                        status.preview.skipped_batches.saturating_add(1);
                }
                poison
            };
            if let Some(poison) = poison {
                fail_preview_poison(input, stats, bus, poison);
                return false;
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

fn check_clock_failure(
    clock: &MonotonicClock,
    input: &LatestSlot<PreviewInput>,
    stats: &Mutex<StreamStats>,
    bus: &OutputBus,
) -> bool {
    if let Some(error) = clock.take_failure() {
        fail_preview_from_failure(input, stats, bus, preview_clock_failure(error));
        true
    } else {
        false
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
            Some(deadline) => match clock.instant_at(deadline) {
                Ok(deadline) => {
                    let timeout = deadline.saturating_duration_since(Instant::now());
                    input.wait_take_timeout(timeout)
                }
                Err(error) => {
                    fail_preview_from_failure(&input, &stats, &bus, preview_clock_failure(error));
                    return;
                }
            },
            None => input.wait_take(),
        };
        if let Some(poison) = input.take_poison() {
            fail_preview_poison(&input, &stats, &bus, poison);
            return;
        }
        if check_clock_failure(&clock, &input, &stats, &bus) {
            return;
        }
        if work.is_none() {
            let closed = input.counters().closed;
            if let Some(poison) = input.take_poison() {
                fail_preview_poison(&input, &stats, &bus, poison);
                return;
            }
            if closed {
                break;
            }
        }
        match work {
            Some(work) => {
                if let Some(poison) = sync_preview_skipped_batches(&mut pipeline, &stats) {
                    fail_preview_poison(&input, &stats, &bus, poison);
                    return;
                }
                let output = pipeline.worker_step_with(Some(work.into_core()), || clock.now());
                if check_clock_failure(&clock, &input, &stats, &bus) {
                    return;
                }
                if !handle_preview_output(&mut pipeline, &input, &stats, &bus, output) {
                    return;
                }
                if let Some(poison) = sync_preview_skipped_batches(&mut pipeline, &stats) {
                    fail_preview_poison(&input, &stats, &bus, poison);
                    return;
                }
                let output = pipeline.worker_step_with(None, || clock.now());
                if check_clock_failure(&clock, &input, &stats, &bus) {
                    return;
                }
                if !handle_preview_output(&mut pipeline, &input, &stats, &bus, output) {
                    return;
                }
            }
            None => {
                if let Some(poison) = sync_preview_skipped_batches(&mut pipeline, &stats) {
                    fail_preview_poison(&input, &stats, &bus, poison);
                    return;
                }
                let output = pipeline.worker_step_with(None, || clock.now());
                if check_clock_failure(&clock, &input, &stats, &bus) {
                    return;
                }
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
    let outcome = PreviewCore::submit_outcome(&result);
    match result {
        Ok(_) => {
            if matches!(outcome, PreviewSubmitOutcome::Replaced) {
                let poison = {
                    let (mut status, poison) =
                        lock_stream_stats_observable(stats, MutexScope::PreviewStats);
                    status.preview.skipped_batches =
                        status.preview.skipped_batches.saturating_add(1);
                    poison
                };
                if let Some(poison) = poison {
                    fail_preview_poison(slot, stats, bus, poison);
                    return;
                }
                bus.request_diagnostics();
            }
        }
        Err(error) => {
            if let Some(poison) = slot.take_poison() {
                fail_preview_poison(slot, stats, bus, poison);
                return;
            }
            let closed = matches!(error, SlotError::Closed);
            let failure = preview_slot_failure(error);
            if closed {
                let (already_latched, poison) = {
                    let (status, poison) =
                        lock_stream_stats_observable(stats, MutexScope::PreviewStats);
                    (status.preview.failure.is_some(), poison)
                };
                if let Some(poison) = poison {
                    fail_preview_poison(slot, stats, bus, poison);
                    return;
                }
                if already_latched {
                    return;
                }
            }
            fail_preview_from_failure(slot, stats, bus, failure);
        }
    }
}
