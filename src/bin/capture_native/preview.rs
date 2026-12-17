use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use crate::diagnostic_category::DiagnosticCategory;
use capture_protocol_core::{configuration, wire};
use native_preview::{LatestSlot, NativePreview, PreviewFrameBuffer, RetainedBytes};
use native_stream_types::{NativeBatch, SensorGeometry};

use super::{
    native_display_policy,
    output::{OutputBus, frame_packet, publish_error},
    state::StreamStats,
};

#[derive(Clone, Copy, Debug)]
pub(crate) struct DisplayCadence {
    interval: Duration,
    next_frame: Instant,
    previous_publication: Option<Instant>,
}

impl DisplayCadence {
    pub(super) fn new(target_fps: u16, now: Instant) -> Self {
        Self {
            interval: Duration::from_secs_f64(1.0 / f64::from(target_fps.max(1))),
            next_frame: now,
            previous_publication: None,
        }
    }

    pub(super) fn set_target_fps(&mut self, target_fps: u16, now: Instant) {
        self.interval = Duration::from_secs_f64(1.0 / f64::from(target_fps.max(1)));
        self.next_frame = self
            .previous_publication
            .map_or(now, |previous| previous + self.interval);
    }

    pub(super) fn clear_publication(&mut self, now: Instant) {
        self.previous_publication = None;
        self.next_frame = now;
    }

    pub(super) fn deadline(&self) -> Instant {
        self.next_frame
    }

    pub(super) fn is_due(&self, now: Instant) -> bool {
        now >= self.next_frame
    }

    pub(super) fn published(&mut self, now: Instant) -> f64 {
        let fps = self
            .previous_publication
            .and_then(|previous| now.checked_duration_since(previous))
            .filter(|duration| !duration.is_zero())
            .map_or(0.0, |duration| 1.0 / duration.as_secs_f64());
        self.previous_publication = Some(now);
        self.next_frame = now + self.interval;
        fps
    }
}

#[derive(Clone)]
pub(super) struct PreviewSettings {
    pub(super) accumulation_ms: u32,
    pub(super) target_fps: u16,
    pub(super) paused: bool,
    pub(super) generation: u64,
    pub(super) display_mode: wire::DisplayMode,
    pub(super) display_preset: wire::DisplayPreset,
}

impl PreviewSettings {
    pub(super) fn visualization(&self) -> configuration::VisualizationSettings {
        configuration::VisualizationSettings {
            accumulation_ms: self.accumulation_ms,
            target_fps: self.target_fps,
            display_mode: self.display_mode,
            display_preset: self.display_preset,
            sampling_policy: wire::VisualizationSamplingPolicy::ReplaceLatest,
        }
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
