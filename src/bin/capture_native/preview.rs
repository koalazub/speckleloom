use std::{
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use crate::diagnostic_category::DiagnosticCategory;
use native_acquisition::{
    DisplayCadenceCore, MonoTime, PREVIEW_SLOT_BYTES_LIMIT, ReplaceLatestSlot, SlotError,
};
use native_preview::{LatestSlotCounters, NativePreview, PreviewFrameBuffer};
use native_stream_types::{NativeBatch, SensorGeometry};

use super::{
    native_display_policy,
    output::{OutputBus, frame_packet, publish_error},
    state::StreamStats,
};

#[derive(Debug)]
pub(crate) struct DisplayCadence {
    core: DisplayCadenceCore,
    origin: Instant,
}

impl DisplayCadence {
    fn monotonic_at(&self, now: Instant) -> MonoTime {
        let nanos = now
            .checked_duration_since(self.origin)
            .map(|duration| u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX))
            .unwrap_or(0);
        MonoTime::from_nanoseconds(nanos)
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

    pub(super) fn is_due(&self, now: Instant) -> bool {
        self.core.is_due(self.monotonic_at(now))
    }

    pub(super) fn published(&mut self, now: Instant) -> f64 {
        self.core.published(self.monotonic_at(now))
    }
}

pub(super) use native_acquisition::PreviewSettings;

#[derive(Clone)]
pub(super) struct PreviewInput {
    pub(super) batch: Option<Arc<NativeBatch>>,
    pub(super) settings: PreviewSettings,
}

impl native_acquisition::RetainedBytes for PreviewInput {
    fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>().saturating_add(
            self.batch
                .as_ref()
                .map_or(0, |batch| batch.retained_bytes()),
        )
    }
}

struct SlotState<T: native_acquisition::RetainedBytes> {
    slot: ReplaceLatestSlot<T>,
    waiting_consumers: usize,
}

pub(super) struct LatestSlot<T: native_acquisition::RetainedBytes> {
    state: Mutex<SlotState<T>>,
    changed: Condvar,
}

impl<T: native_acquisition::RetainedBytes> Default for LatestSlot<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: native_acquisition::RetainedBytes> LatestSlot<T> {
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

pub(super) fn preview_worker(
    input: Arc<LatestSlot<PreviewInput>>,
    geometry: SensorGeometry,
    initial_accumulation_ms: u32,
    initial_target_fps: u16,
    stats: Arc<Mutex<StreamStats>>,
    bus: Arc<OutputBus>,
) {
    let initial = match NativePreview::new_full_resolution(
        geometry.width(),
        geometry.height(),
        initial_accumulation_ms,
    ) {
        Ok(preview) => preview,
        Err(error) => {
            fail_preview(
                &input,
                &stats,
                &bus,
                DiagnosticCategory::PreviewInit,
                format!("native preview could not initialize: {error}"),
            );
            return;
        }
    };
    let mut preview = initial;
    let mut frame_buffer = PreviewFrameBuffer::new();
    let mut generation = None;
    let mut display_policy = None::<native_display_policy::AutomaticDisplayController>;
    let mut sequence = 0u64;
    let mut cadence = DisplayCadence::new(initial_target_fps, Instant::now());
    let mut dirty = false;
    let mut paused = false;
    let mut processing = Duration::ZERO;
    let mut work = input.wait_take();
    loop {
        if let Some(next) = work.take() {
            let work = next;
            let changed = Some(work.settings.generation) != generation;
            if changed {
                let controller = match native_display_policy::AutomaticDisplayController::new(
                    work.settings.visualization(),
                ) {
                    Ok(controller) => controller,
                    Err(error) => {
                        fail_preview(
                            &input,
                            &stats,
                            &bus,
                            DiagnosticCategory::PreviewSettings,
                            error,
                        );
                        return;
                    }
                };
                if let Err(error) = preview.set_accumulation_ms(work.settings.accumulation_ms) {
                    fail_preview(
                        &input,
                        &stats,
                        &bus,
                        DiagnosticCategory::PreviewSettings,
                        format!("native preview settings failed: {error}"),
                    );
                    return;
                }
                if let Err(error) = preview.reset() {
                    fail_preview(
                        &input,
                        &stats,
                        &bus,
                        DiagnosticCategory::PreviewSettings,
                        format!("native preview reset failed: {error}"),
                    );
                    return;
                }
                dirty = false;
                generation = Some(work.settings.generation);
                display_policy = Some(controller);
                cadence.set_target_fps(work.settings.target_fps, Instant::now());
            }
            let Some(policy) = display_policy.as_ref() else {
                fail_preview(
                    &input,
                    &stats,
                    &bus,
                    DiagnosticCategory::PreviewSettings,
                    "native display policy was not initialized".into(),
                );
                return;
            };
            let applied = policy.applied();
            {
                let mut status = stats
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                status.preview.paused = work.settings.paused;
                status.preview.applied_generation = work.settings.generation;
                status.preview.applied_settings = Some(work.settings.visualization());
                status.preview.accumulation_ms = applied.accumulation_ms;
                status.preview.display_policy = Some(applied);
                status.preview.error = None;
            }
            paused = work.settings.paused;
            if paused {
                dirty = false;
                bus.clear_frame();
                cadence.clear_publication(Instant::now());
            }
            if changed || work.batch.is_none() {
                bus.force_diagnostics();
                bus.wake_session();
            }
            if !paused && let Some(batch) = work.batch {
                let started = Instant::now();
                let Some(policy) = display_policy.as_mut() else {
                    fail_preview(
                        &input,
                        &stats,
                        &bus,
                        DiagnosticCategory::PreviewSettings,
                        "native display policy was not initialized".into(),
                    );
                    return;
                };
                if let Some(applied) = policy.observe(&batch, started) {
                    if let Err(error) = preview.set_accumulation_ms(applied.accumulation_ms) {
                        fail_preview(
                            &input,
                            &stats,
                            &bus,
                            DiagnosticCategory::PreviewSettings,
                            error.to_string(),
                        );
                        return;
                    }
                    let mut status = stats
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    status.preview.accumulation_ms = applied.accumulation_ms;
                    status.preview.display_policy = Some(applied);
                }
                if let Err(error) = preview.update(&batch) {
                    fail_preview(
                        &input,
                        &stats,
                        &bus,
                        DiagnosticCategory::PreviewUpdate,
                        format!("native preview update failed: {error}"),
                    );
                    return;
                }
                processing += started.elapsed();
                dirty = true;
            }
        }
        if dirty && !paused && cadence.is_due(Instant::now()) {
            let started = Instant::now();
            let frame = match preview.render_into(&mut frame_buffer) {
                Ok(frame) => frame,
                Err(error) => {
                    fail_preview(
                        &input,
                        &stats,
                        &bus,
                        DiagnosticCategory::PreviewFrame,
                        format!("native preview frame failed: {error}"),
                    );
                    return;
                }
            };
            sequence = sequence.saturating_add(1);
            let packet = match frame_packet(frame, sequence) {
                Ok(packet) => packet,
                Err(error) => {
                    fail_preview(
                        &input,
                        &stats,
                        &bus,
                        DiagnosticCategory::PreviewFrame,
                        error,
                    );
                    return;
                }
            };
            let replaced = bus.publish_frame(packet);
            let fps = cadence.published(Instant::now());
            {
                let mut status = stats
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                status.preview.sequence = sequence;
                status.preview.fps = fps;
                status.preview.processing_ms =
                    (processing + started.elapsed()).as_secs_f64() * 1000.0;
                if replaced {
                    status.preview.skipped_batches =
                        status.preview.skipped_batches.saturating_add(1);
                }
            }
            processing = Duration::ZERO;
            dirty = false;
            bus.request_diagnostics();
        }
        work = if dirty && !paused {
            input.wait_take_timeout(cadence.deadline().saturating_duration_since(Instant::now()))
        } else {
            input.wait_take()
        };
        if work.is_none() && input.counters().closed {
            break;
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
    match slot.publish(input) {
        Ok(Some(replaced)) if replaced.batch.is_some() => {
            stats
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .preview
                .skipped_batches += 1;
            bus.request_diagnostics();
        }
        Ok(_) => {}
        Err(_) => {}
    }
}
