use std::mem::size_of;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use native_stream_types::MAX_NATIVE_BATCH_EVENTS;
pub use native_stream_types::{NativeBatch, NativePreviewFrame};

mod metal_accumulator;

use metal_accumulator::{MetalAccumulator, MetalAccumulatorConfiguration};

pub const MAX_SENSOR_PIXELS: u64 = 64_000_000;
pub const MAX_SENSOR_DIMENSION: u32 = u16::MAX as u32 + 1;
pub const MAX_ACCUMULATION_MS: u32 = 10_000;
pub const MAX_PREVIEW_MEMORY_BYTES: usize = 192 * 1024 * 1024;
pub const WIRE_PREVIEW_MAX_EDGE: u32 = 640;
pub const PREVIEW_TIME_BUCKETS: usize = 10;

pub trait RetainedBytes {
    fn retained_bytes(&self) -> usize;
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

impl RetainedBytes for NativePreviewFrame {
    fn retained_bytes(&self) -> usize {
        size_of::<Self>().saturating_add(self.pixels.capacity())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LatestSlotCounters {
    pub publications: u64,
    pub replacements: u64,
    pub takes: u64,
    pub pending_items: usize,
    pub pending_bytes: usize,
    pub waiting_consumers: usize,
    pub closed: bool,
}

struct LatestSlotState<T> {
    pending: Option<T>,
    pending_bytes: usize,
    publications: u64,
    replacements: u64,
    takes: u64,
    waiting_consumers: usize,
    closed: bool,
}

struct LatestSlotShared<T> {
    state: Mutex<LatestSlotState<T>>,
    changed: Condvar,
}

pub struct LatestSlot<T: RetainedBytes> {
    shared: Arc<LatestSlotShared<T>>,
}

impl<T: RetainedBytes> Clone for LatestSlot<T> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<T: RetainedBytes> Default for LatestSlot<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: RetainedBytes> LatestSlot<T> {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(LatestSlotShared {
                state: Mutex::new(LatestSlotState {
                    pending: None,
                    pending_bytes: 0,
                    publications: 0,
                    replacements: 0,
                    takes: 0,
                    waiting_consumers: 0,
                    closed: false,
                }),
                changed: Condvar::new(),
            }),
        }
    }

    pub fn publish(&self, item: T) -> Result<Option<T>, T> {
        let item_bytes = item.retained_bytes();
        let mut state = self.lock_state();
        if state.closed {
            return Err(item);
        }
        let replaced = state.pending.replace(item);
        state.pending_bytes = item_bytes;
        state.publications = state.publications.saturating_add(1);
        if replaced.is_some() {
            state.replacements = state.replacements.saturating_add(1);
        }
        self.shared.changed.notify_one();
        Ok(replaced)
    }

    pub fn take(&self) -> Option<T> {
        let mut state = self.lock_state();
        let item = state.pending.take();
        if item.is_some() {
            state.pending_bytes = 0;
            state.takes = state.takes.saturating_add(1);
            self.shared.changed.notify_all();
        }
        item
    }

    pub fn wait_take(&self) -> Option<T> {
        let mut state = self.lock_state();
        state.waiting_consumers = state.waiting_consumers.saturating_add(1);
        self.shared.changed.notify_all();
        loop {
            if let Some(item) = state.pending.take() {
                state.pending_bytes = 0;
                state.takes = state.takes.saturating_add(1);
                state.waiting_consumers = state.waiting_consumers.saturating_sub(1);
                self.shared.changed.notify_all();
                return Some(item);
            }
            if state.closed {
                state.waiting_consumers = state.waiting_consumers.saturating_sub(1);
                self.shared.changed.notify_all();
                return None;
            }
            state = self
                .shared
                .changed
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    pub fn wait_take_timeout(&self, timeout: Duration) -> Option<T> {
        let mut state = self.lock_state();
        state.waiting_consumers = state.waiting_consumers.saturating_add(1);
        self.shared.changed.notify_all();
        let (mut state, _) = self
            .shared
            .changed
            .wait_timeout_while(state, timeout, |state| {
                state.pending.is_none() && !state.closed
            })
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.waiting_consumers = state.waiting_consumers.saturating_sub(1);
        let item = state.pending.take();
        if item.is_some() {
            state.pending_bytes = 0;
            state.takes = state.takes.saturating_add(1);
        }
        self.shared.changed.notify_all();
        item
    }

    pub fn close(&self) {
        let mut state = self.lock_state();
        state.closed = true;
        self.shared.changed.notify_all();
    }

    pub fn counters(&self) -> LatestSlotCounters {
        let state = self.lock_state();
        LatestSlotCounters {
            publications: state.publications,
            replacements: state.replacements,
            takes: state.takes,
            pending_items: usize::from(state.pending.is_some()),
            pending_bytes: state.pending_bytes,
            waiting_consumers: state.waiting_consumers,
            closed: state.closed,
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, LatestSlotState<T>> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativePreviewStats {
    pub batches_processed: u64,
    pub events_processed: u64,
    pub frames_built: u64,
    pub frame_pixel_bytes_built: u64,
    pub retained_capacity_bytes: usize,
    pub maximum_frame_bytes: usize,
    pub accumulation_ms: u32,
    pub sensor_clock_us: Option<u64>,
    pub last_batch_age: Option<Duration>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewAccumulator {
    Cpu,
    Metal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewResolution {
    Sensor,
    LongestEdge(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreviewConfig {
    pub resolution: PreviewResolution,
    pub accumulator: PreviewAccumulator,
    pub memory_limit_bytes: usize,
}

impl PreviewConfig {
    pub const fn wire(accumulator: PreviewAccumulator) -> Self {
        Self {
            resolution: PreviewResolution::LongestEdge(WIRE_PREVIEW_MAX_EDGE),
            accumulator,
            memory_limit_bytes: MAX_PREVIEW_MEMORY_BYTES,
        }
    }

    pub const fn full_resolution(accumulator: PreviewAccumulator) -> Self {
        Self {
            resolution: PreviewResolution::Sensor,
            accumulator,
            memory_limit_bytes: MAX_PREVIEW_MEMORY_BYTES,
        }
    }
}

pub fn metal_accumulator_available() -> bool {
    metal_accumulator::available()
}

pub struct NativePreview {
    sensor_width: u32,
    sensor_height: u32,
    width: u32,
    height: u32,
    accumulation_ms: u32,
    memory_limit_bytes: usize,
    bucket_us: u64,
    bucket_count: usize,
    x_cells: Vec<usize>,
    y_offsets: Vec<usize>,
    positive: Vec<u32>,
    negative: Vec<u32>,
    last_bucket: Option<u64>,
    last_event_t_us: Option<u64>,
    sensor_clock_us: Option<u64>,
    received_at: Option<Instant>,
    sequence: u64,
    batches_processed: u64,
    events_processed: u64,
    frames_built: u64,
    frame_pixel_bytes_built: u64,
    accumulator: PreviewAccumulator,
    metal: Option<MetalAccumulator>,
}

impl NativePreview {
    pub fn new(
        sensor_width: u32,
        sensor_height: u32,
        accumulation_ms: u32,
    ) -> Result<Self, String> {
        Self::new_with_config(
            sensor_width,
            sensor_height,
            accumulation_ms,
            PreviewConfig::wire(PreviewAccumulator::Cpu),
        )
    }

    pub fn new_full_resolution(
        sensor_width: u32,
        sensor_height: u32,
        accumulation_ms: u32,
    ) -> Result<Self, String> {
        Self::new_with_config(
            sensor_width,
            sensor_height,
            accumulation_ms,
            PreviewConfig::full_resolution(PreviewAccumulator::Cpu),
        )
    }

    pub fn new_with_config(
        sensor_width: u32,
        sensor_height: u32,
        accumulation_ms: u32,
        config: PreviewConfig,
    ) -> Result<Self, String> {
        validate_accumulation_ms(accumulation_ms)?;
        if config.memory_limit_bytes == 0 || config.memory_limit_bytes > MAX_PREVIEW_MEMORY_BYTES {
            return Err("preview memory limit is outside the process bound".to_owned());
        }
        if sensor_width == 0 || sensor_height == 0 {
            return Err("sensor dimensions must be positive".to_owned());
        }
        if sensor_width > MAX_SENSOR_DIMENSION || sensor_height > MAX_SENSOR_DIMENSION {
            return Err("sensor dimensions exceed the event coordinate range".to_owned());
        }
        let sensor_pixels = u64::from(sensor_width) * u64::from(sensor_height);
        if sensor_pixels > MAX_SENSOR_PIXELS {
            return Err("sensor dimensions exceed the preview safety limit".to_owned());
        }
        let (_, bucket_us, bucket_count) = accumulation_layout(accumulation_ms);
        let requested = requested_dimensions(sensor_width, sensor_height, config.resolution)?;
        let (width, height) = fit_preview_dimensions(
            sensor_width,
            sensor_height,
            requested,
            bucket_count,
            config.memory_limit_bytes,
        )?;
        let mut x_cells = Vec::new();
        x_cells
            .try_reserve_exact(sensor_width as usize)
            .map_err(|error| format!("cannot reserve preview column mapping: {error}"))?;
        x_cells.extend(
            (0..sensor_width)
                .map(|x| (u64::from(x) * u64::from(width) / u64::from(sensor_width)) as usize),
        );
        let mut y_offsets = Vec::new();
        y_offsets
            .try_reserve_exact(sensor_height as usize)
            .map_err(|error| format!("cannot reserve preview row mapping: {error}"))?;
        y_offsets.extend((0..sensor_height).map(|y| {
            (u64::from(y) * u64::from(height) / u64::from(sensor_height)) as usize * width as usize
        }));
        let mut preview = Self {
            sensor_width,
            sensor_height,
            width,
            height,
            accumulation_ms,
            memory_limit_bytes: config.memory_limit_bytes,
            bucket_us,
            bucket_count,
            x_cells,
            y_offsets,
            positive: Vec::new(),
            negative: Vec::new(),
            last_bucket: None,
            last_event_t_us: None,
            sensor_clock_us: None,
            received_at: None,
            sequence: 0,
            batches_processed: 0,
            events_processed: 0,
            frames_built: 0,
            frame_pixel_bytes_built: 0,
            accumulator: PreviewAccumulator::Cpu,
            metal: None,
        };
        if config.accumulator == PreviewAccumulator::Metal
            && let Some(metal_bytes) = metal_accumulator::estimated_allocated_bytes(
                sensor_width,
                sensor_height,
                width,
                height,
                bucket_count,
            )
            && preview
                .retained_bytes()
                .saturating_add(metal_bytes)
                .saturating_add(preview.maximum_frame_bytes())
                <= config.memory_limit_bytes
            && let Ok(metal) = MetalAccumulator::new(MetalAccumulatorConfiguration {
                sensor_width,
                sensor_height,
                width,
                height,
                bucket_count,
                x_cells: &preview.x_cells,
                y_offsets: &preview.y_offsets,
                memory_limit_bytes: config.memory_limit_bytes,
            })
        {
            preview.metal = Some(metal);
            preview.accumulator = PreviewAccumulator::Metal;
        }
        if preview
            .retained_bytes()
            .saturating_add(preview.gpu_retained_bytes())
            .saturating_add(preview.maximum_frame_bytes())
            > config.memory_limit_bytes
        {
            preview.metal = None;
            preview.accumulator = PreviewAccumulator::Cpu;
        }
        if preview.metal.is_none() {
            preview.ensure_cpu_histograms()?;
        }
        Ok(preview)
    }

    pub fn accumulator(&self) -> PreviewAccumulator {
        self.accumulator
    }

    pub fn gpu_retained_bytes(&self) -> usize {
        self.metal
            .as_ref()
            .map_or(0, MetalAccumulator::allocated_bytes)
    }

    pub fn update(&mut self, batch: &NativeBatch) -> Result<(), String> {
        if batch.events.len() > MAX_NATIVE_BATCH_EVENTS {
            return Err("event batch exceeds the native preview limit".to_owned());
        }
        if let Some(previous_clock) = self.sensor_clock_us
            && batch.sensor_clock_us < previous_clock
        {
            return Err("sensor clock regressed; reset the preview before reuse".to_owned());
        }
        let current_bucket = batch.sensor_clock_us / self.bucket_us;
        let bucket_us = self.bucket_us;
        if self.metal.is_none() {
            self.ensure_cpu_histograms()?;
        }
        if let Some(metal) = self.metal.as_mut() {
            metal.begin(batch.sensor_clock_us, bucket_us);
        }
        let mut previous_event_t_us = self.last_event_t_us;
        for event in &batch.events {
            if u32::from(event.x) >= self.sensor_width || u32::from(event.y) >= self.sensor_height {
                return Err("event coordinates are outside sensor geometry".to_owned());
            }
            if let Some(previous) = previous_event_t_us
                && event.t_us < previous
            {
                return Err("event timestamps regressed; reset the preview before reuse".to_owned());
            }
            if event.t_us > batch.sensor_clock_us {
                return Err("event timestamp exceeds the batch sensor clock".to_owned());
            }
            previous_event_t_us = Some(event.t_us);
            if let Some(metal) = self.metal.as_mut() {
                metal.push_event(*event);
            }
        }
        if let Some(metal) = self.metal.as_mut() {
            metal.finish(self.last_bucket)?;
            self.last_bucket = Some(match self.last_bucket {
                Some(last) if last >= current_bucket => last,
                _ => current_bucket,
            });
        } else {
            self.accumulate_cpu(batch, current_bucket);
        }
        self.last_event_t_us = previous_event_t_us;
        self.sensor_clock_us = Some(batch.sensor_clock_us);
        self.received_at = Some(batch.received_at);
        self.batches_processed = self.batches_processed.saturating_add(1);
        self.events_processed = self
            .events_processed
            .saturating_add(batch.events.len() as u64);
        Ok(())
    }

    pub fn frame(&mut self) -> Result<NativePreviewFrame, String> {
        let received_at = self
            .received_at
            .ok_or_else(|| "preview has not received a native batch".to_owned())?;
        let sequence = self
            .sequence
            .checked_add(1)
            .ok_or_else(|| "preview frame sequence exhausted".to_owned())?;
        if self.metal.is_none() {
            self.ensure_cpu_histograms()?;
        }
        let cells = cell_count(self.width, self.height)?;
        let mut pixels = Vec::new();
        pixels
            .try_reserve_exact(cells)
            .map_err(|error| format!("cannot reserve preview frame pixels: {error}"))?;
        pixels.resize(cells, 0);
        if let Some(metal) = self.metal.as_ref() {
            metal.render(&mut pixels)?;
        } else {
            self.render_cpu(&mut pixels);
        }
        let frame = NativePreviewFrame {
            sequence,
            width: self.width,
            height: self.height,
            sensor_width: self.sensor_width,
            sensor_height: self.sensor_height,
            sensor_clock_us: self.sensor_clock_us.unwrap_or(0),
            received_at,
            pixels,
        };
        if self
            .retained_bytes()
            .saturating_add(self.gpu_retained_bytes())
            .saturating_add(frame.retained_bytes())
            > self.memory_limit_bytes
        {
            return Err("preview frame exceeds the memory limit".to_owned());
        }
        self.sequence = sequence;
        self.frames_built = self.frames_built.saturating_add(1);
        self.frame_pixel_bytes_built = self
            .frame_pixel_bytes_built
            .saturating_add(frame.pixels.len() as u64);
        Ok(frame)
    }

    pub fn reset(&mut self) {
        self.positive.fill(0);
        self.negative.fill(0);
        self.last_bucket = None;
        self.last_event_t_us = None;
        self.sensor_clock_us = None;
        self.received_at = None;
        let cleared = match self.metal.as_ref() {
            Some(metal) => metal.clear_counts(),
            None => true,
        };
        if !cleared {
            self.metal = None;
            self.accumulator = PreviewAccumulator::Cpu;
        }
    }

    pub fn set_accumulation_ms(&mut self, accumulation_ms: u32) -> Result<(), String> {
        validate_accumulation_ms(accumulation_ms)?;
        if accumulation_ms == self.accumulation_ms {
            return Ok(());
        }
        let (_, bucket_us, bucket_count) = accumulation_layout(accumulation_ms);
        if bucket_count != self.bucket_count {
            return Err("preview bucket count changed unexpectedly".to_owned());
        }
        self.positive.fill(0);
        self.negative.fill(0);
        self.accumulation_ms = accumulation_ms;
        self.bucket_us = bucket_us;
        self.last_bucket = None;
        let cleared = match self.metal.as_ref() {
            Some(metal) => metal.clear_counts(),
            None => true,
        };
        if !cleared {
            self.metal = None;
            self.accumulator = PreviewAccumulator::Cpu;
        }
        Ok(())
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn memory_limit_bytes(&self) -> usize {
        self.memory_limit_bytes
    }

    fn maximum_frame_bytes(&self) -> usize {
        (self.width as usize)
            .saturating_mul(self.height as usize)
            .saturating_add(size_of::<NativePreviewFrame>())
    }

    fn ensure_cpu_histograms(&mut self) -> Result<(), String> {
        if !self.positive.is_empty() {
            return Ok(());
        }
        let cells = cell_count(self.width, self.height)?;
        let entries = cells
            .checked_mul(self.bucket_count)
            .ok_or_else(|| "preview histogram size overflow".to_owned())?;
        let histogram_bytes = entries
            .checked_mul(size_of::<u32>())
            .and_then(|bytes| bytes.checked_mul(2))
            .ok_or_else(|| "preview histogram byte size overflow".to_owned())?;
        if self
            .retained_bytes()
            .saturating_add(histogram_bytes)
            .saturating_add(self.maximum_frame_bytes())
            > self.memory_limit_bytes
        {
            return Err("preview CPU fallback exceeds the memory limit".to_owned());
        }
        let mut positive = Vec::new();
        positive
            .try_reserve_exact(entries)
            .map_err(|error| format!("cannot reserve ON preview histogram: {error}"))?;
        positive.resize(entries, 0);
        let mut negative = Vec::new();
        negative
            .try_reserve_exact(entries)
            .map_err(|error| format!("cannot reserve OFF preview histogram: {error}"))?;
        negative.resize(entries, 0);
        self.positive = positive;
        self.negative = negative;
        self.accumulator = PreviewAccumulator::Cpu;
        Ok(())
    }

    pub fn retained_bytes(&self) -> usize {
        size_of::<Self>()
            .saturating_add(self.x_cells.capacity().saturating_mul(size_of::<usize>()))
            .saturating_add(self.y_offsets.capacity().saturating_mul(size_of::<usize>()))
            .saturating_add(self.positive.capacity().saturating_mul(size_of::<u32>()))
            .saturating_add(self.negative.capacity().saturating_mul(size_of::<u32>()))
    }

    pub fn stats(&self) -> NativePreviewStats {
        NativePreviewStats {
            batches_processed: self.batches_processed,
            events_processed: self.events_processed,
            frames_built: self.frames_built,
            frame_pixel_bytes_built: self.frame_pixel_bytes_built,
            retained_capacity_bytes: self.retained_bytes(),
            maximum_frame_bytes: self.maximum_frame_bytes(),
            accumulation_ms: self.accumulation_ms,
            sensor_clock_us: self.sensor_clock_us,
            last_batch_age: self
                .received_at
                .map(|received_at| Instant::now().saturating_duration_since(received_at)),
        }
    }

    fn accumulate_cpu(&mut self, batch: &NativeBatch, current_bucket: u64) {
        let cells = self.width as usize * self.height as usize;
        let oldest_bucket = current_bucket.saturating_sub(self.bucket_count as u64 - 1);
        let window_start_us = oldest_bucket * self.bucket_us;
        let mut bucket_end_us = Some(0);
        let mut slot_offset = 0;
        for event in batch
            .events
            .iter()
            .filter(|event| event.t_us >= window_start_us)
        {
            if bucket_end_us.is_some_and(|end| event.t_us >= end) {
                let bucket = event.t_us / self.bucket_us;
                self.advance_to_bucket(bucket);
                slot_offset = (bucket % self.bucket_count as u64) as usize * cells;
                bucket_end_us = bucket
                    .checked_add(1)
                    .and_then(|next| next.checked_mul(self.bucket_us));
            }
            let index = slot_offset
                + self.y_offsets[usize::from(event.y)]
                + self.x_cells[usize::from(event.x)];
            let counts = if event.on {
                &mut self.positive
            } else {
                &mut self.negative
            };
            counts[index] = counts[index].saturating_add(1);
        }
        self.advance_to_bucket(current_bucket);
    }

    fn render_cpu(&self, pixels: &mut [u8]) {
        let cells = self.width as usize * self.height as usize;
        for (block, output) in pixels.chunks_mut(1024).enumerate() {
            let mut balances = [0_i64; 1024];
            let offset = block * 1024;
            for bucket in 0..self.bucket_count {
                let start = bucket * cells + offset;
                let end = start + output.len();
                for ((balance, positive), negative) in balances
                    .iter_mut()
                    .zip(&self.positive[start..end])
                    .zip(&self.negative[start..end])
                {
                    *balance += i64::from(*positive) - i64::from(*negative);
                }
            }
            for (pixel, balance) in output.iter_mut().zip(balances) {
                *pixel = match balance.cmp(&0) {
                    std::cmp::Ordering::Greater => 1,
                    std::cmp::Ordering::Less => 2,
                    std::cmp::Ordering::Equal => 0,
                };
            }
        }
    }

    fn advance_to_bucket(&mut self, bucket: u64) {
        let Some(last_bucket) = self.last_bucket else {
            self.last_bucket = Some(bucket);
            return;
        };
        if bucket <= last_bucket {
            return;
        }
        let advance = bucket
            .saturating_sub(last_bucket)
            .min(self.bucket_count as u64) as usize;
        let cells = self.width as usize * self.height as usize;
        if advance == self.bucket_count {
            self.positive.fill(0);
            self.negative.fill(0);
        } else {
            for step in 1..=advance {
                let slot = ((last_bucket % self.bucket_count as u64 + step as u64)
                    % self.bucket_count as u64) as usize;
                let start = slot * cells;
                let end = start + cells;
                self.positive[start..end].fill(0);
                self.negative[start..end].fill(0);
            }
        }
        self.last_bucket = Some(bucket);
    }
}

fn validate_accumulation_ms(accumulation_ms: u32) -> Result<(), String> {
    if !(1..=MAX_ACCUMULATION_MS).contains(&accumulation_ms) {
        return Err("accumulation-ms must be between 1 and 10000".to_owned());
    }
    Ok(())
}

fn accumulation_layout(accumulation_ms: u32) -> (u64, u64, usize) {
    let window_us = u64::from(accumulation_ms) * 1_000;
    let bucket_us = (window_us / PREVIEW_TIME_BUCKETS as u64).max(1);
    let bucket_count = window_us.div_ceil(bucket_us) as usize;
    (window_us, bucket_us, bucket_count)
}

fn requested_dimensions(
    sensor_width: u32,
    sensor_height: u32,
    resolution: PreviewResolution,
) -> Result<(u32, u32), String> {
    match resolution {
        PreviewResolution::Sensor => Ok((sensor_width, sensor_height)),
        PreviewResolution::LongestEdge(0) => {
            Err("preview longest edge must be positive".to_owned())
        }
        PreviewResolution::LongestEdge(edge) => {
            Ok(scale_to_edge(sensor_width, sensor_height, edge))
        }
    }
}

fn scale_to_edge(sensor_width: u32, sensor_height: u32, edge: u32) -> (u32, u32) {
    let longest = u64::from(sensor_width.max(sensor_height));
    if longest <= u64::from(edge) {
        return (sensor_width, sensor_height);
    }
    let edge = u64::from(edge);
    let width = (u64::from(sensor_width) * edge / longest).max(1) as u32;
    let height = (u64::from(sensor_height) * edge / longest).max(1) as u32;
    (width, height)
}

fn preview_required_bytes(
    cells: usize,
    bucket_count: usize,
    sensor_width: u32,
    sensor_height: u32,
) -> Option<usize> {
    let histogram_entries = cells.checked_mul(bucket_count)?;
    let histogram_bytes = histogram_entries
        .checked_mul(size_of::<u32>())?
        .checked_mul(2)?;
    size_of::<NativePreview>()
        .checked_add(histogram_bytes)?
        .checked_add(
            (sensor_width as usize)
                .checked_add(sensor_height as usize)?
                .checked_mul(size_of::<usize>())?,
        )?
        .checked_add(cells)?
        .checked_add(size_of::<NativePreviewFrame>())
}

fn fit_preview_dimensions(
    sensor_width: u32,
    sensor_height: u32,
    requested: (u32, u32),
    bucket_count: usize,
    memory_limit_bytes: usize,
) -> Result<(u32, u32), String> {
    let fits = |width, height| {
        cell_count(width, height)
            .ok()
            .and_then(|cells| {
                preview_required_bytes(cells, bucket_count, sensor_width, sensor_height)
            })
            .is_some_and(|bytes| bytes <= memory_limit_bytes)
    };
    if fits(requested.0, requested.1) {
        return Ok(requested);
    }
    let mut low = 1_u32;
    let mut high = requested.0.max(requested.1);
    let mut best = None;
    while low <= high {
        let middle = low + (high - low) / 2;
        let candidate = scale_to_edge(sensor_width, sensor_height, middle);
        if fits(candidate.0, candidate.1) {
            best = Some(candidate);
            if middle == u32::MAX {
                break;
            }
            low = middle + 1;
        } else if middle == 1 {
            break;
        } else {
            high = middle - 1;
        }
    }
    best.ok_or_else(|| "preview buffers cannot fit the memory limit".to_owned())
}

fn cell_count(width: u32, height: u32) -> Result<usize, String> {
    (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "preview dimensions overflow addressable memory".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::thread;

    fn event(t_us: u64, x: u16, y: u16, on: bool) -> native_stream_types::NativeEvent {
        native_stream_types::NativeEvent { t_us, x, y, on }
    }

    fn batch(events: Vec<native_stream_types::NativeEvent>, sensor_clock_us: u64) -> NativeBatch {
        NativeBatch {
            events,
            triggers: Vec::new(),
            sensor_clock_us,
            received_at: Instant::now(),
            health: None,
        }
    }

    fn frame(sequence: u64, pixels: Vec<u8>) -> NativePreviewFrame {
        NativePreviewFrame {
            sequence,
            width: pixels.len() as u32,
            height: 1,
            sensor_width: pixels.len() as u32,
            sensor_height: 1,
            sensor_clock_us: sequence,
            received_at: Instant::now(),
            pixels,
        }
    }

    fn synthetic_batches(repetitions: u64) -> Vec<NativeBatch> {
        (0..repetitions)
            .map(|batch_index| {
                let start_clock_us = batch_index * 10_000;
                let events = (0..MAX_NATIVE_BATCH_EVENTS)
                    .map(|index| {
                        event(
                            start_clock_us + index as u64 / 20,
                            ((index * 7_919) % 1_280) as u16,
                            ((index * 104_729) % 720) as u16,
                            index % 2 == 0,
                        )
                    })
                    .collect();
                let sensor_clock_us = start_clock_us + (MAX_NATIVE_BATCH_EVENTS as u64 - 1) / 20;
                batch(events, sensor_clock_us)
            })
            .collect()
    }

    fn preview_with(
        accumulator: PreviewAccumulator,
        width: u32,
        height: u32,
        accumulation_ms: u32,
    ) -> NativePreview {
        NativePreview::new_with_config(
            width,
            height,
            accumulation_ms,
            PreviewConfig::wire(accumulator),
        )
        .unwrap()
    }

    fn full_preview_with(
        accumulator: PreviewAccumulator,
        width: u32,
        height: u32,
        accumulation_ms: u32,
    ) -> NativePreview {
        NativePreview::new_with_config(
            width,
            height,
            accumulation_ms,
            PreviewConfig::full_resolution(accumulator),
        )
        .unwrap()
    }

    fn assert_metal_or_fallback(preview: &NativePreview) {
        let expected = if metal_accumulator_available() {
            PreviewAccumulator::Metal
        } else {
            PreviewAccumulator::Cpu
        };
        assert_eq!(preview.accumulator(), expected);
    }

    fn assert_accumulators_match(
        cpu: &mut NativePreview,
        metal: &mut NativePreview,
        events: &[native_stream_types::NativeEvent],
        sensor_clock_us: u64,
    ) {
        cpu.update(&batch(events.to_vec(), sensor_clock_us))
            .unwrap();
        metal
            .update(&batch(events.to_vec(), sensor_clock_us))
            .unwrap();
        let cpu_frame = cpu.frame().unwrap();
        let metal_frame = metal.frame().unwrap();
        assert_eq!(cpu_frame.sequence, metal_frame.sequence);
        assert_eq!(cpu_frame.width, metal_frame.width);
        assert_eq!(cpu_frame.height, metal_frame.height);
        assert_eq!(cpu_frame.sensor_width, metal_frame.sensor_width);
        assert_eq!(cpu_frame.sensor_height, metal_frame.sensor_height);
        assert_eq!(cpu_frame.sensor_clock_us, metal_frame.sensor_clock_us);
        assert_eq!(cpu_frame.pixels, metal_frame.pixels);
        let cpu_stats = cpu.stats();
        let metal_stats = metal.stats();
        assert_eq!(cpu_stats.batches_processed, metal_stats.batches_processed);
        assert_eq!(cpu_stats.events_processed, metal_stats.events_processed);
        assert_eq!(cpu_stats.frames_built, metal_stats.frames_built);
        assert_eq!(
            cpu_stats.frame_pixel_bytes_built,
            metal_stats.frame_pixel_bytes_built
        );
        assert!(
            metal_stats.retained_capacity_bytes <= cpu_stats.retained_capacity_bytes,
            "Metal preview must not retain more CPU histogram memory"
        );
        assert_eq!(
            cpu_stats.maximum_frame_bytes,
            metal_stats.maximum_frame_bytes
        );
        assert_eq!(cpu_stats.accumulation_ms, metal_stats.accumulation_ms);
        assert_eq!(cpu_stats.sensor_clock_us, metal_stats.sensor_clock_us);
        if let Some(accumulator) = metal.metal.as_ref() {
            let (positive, negative) = accumulator.read_counts().unwrap();
            assert_eq!(cpu.positive, positive);
            assert_eq!(cpu.negative, negative);
        }
    }

    #[test]
    fn counts_on_off_and_ties_match_the_count_window_contract() {
        let mut preview = NativePreview::new(3, 1, 10).unwrap();
        let input = batch(
            vec![
                event(10, 0, 0, true),
                event(10, 0, 0, true),
                event(10, 0, 0, false),
                event(10, 1, 0, false),
                event(10, 1, 0, false),
                event(10, 1, 0, true),
                event(10, 2, 0, true),
                event(10, 2, 0, false),
            ],
            10,
        );
        preview.update(&input).unwrap();
        let output = preview.frame().unwrap();
        assert_eq!(output.pixels, vec![1, 2, 0]);
        assert_eq!(output.sensor_clock_us, 10);
        assert_eq!(output.received_at, input.received_at);
        assert_eq!(output.sequence, 1);
    }

    #[test]
    fn bucket_edges_expire_only_the_oldest_ring_slot() {
        let mut preview = NativePreview::new(1, 1, 10).unwrap();
        let first = batch(vec![event(999, 0, 0, true)], 999);
        preview.update(&first).unwrap();
        assert_eq!(preview.frame().unwrap().pixels, vec![1]);
        let second = batch(vec![event(1_000, 0, 0, false)], 1_000);
        preview.update(&second).unwrap();
        assert_eq!(preview.frame().unwrap().pixels, vec![0]);
        let tenth = batch(vec![event(10_000, 0, 0, true)], 10_000);
        preview.update(&tenth).unwrap();
        assert_eq!(preview.frame().unwrap().pixels, vec![0]);
        let eleventh = batch(vec![event(11_000, 0, 0, true)], 11_000);
        preview.update(&eleventh).unwrap();
        assert_eq!(preview.frame().unwrap().pixels, vec![1]);
    }

    #[test]
    fn empty_and_trigger_only_batches_expire_pixels_on_the_sensor_clock() {
        let mut preview = NativePreview::new(1, 1, 10).unwrap();
        preview
            .update(&batch(vec![event(999, 0, 0, true)], 999))
            .unwrap();
        preview.update(&batch(Vec::new(), 9_999)).unwrap();
        assert_eq!(preview.frame().unwrap().pixels, vec![1]);
        let mut trigger_only = batch(Vec::new(), 10_000);
        trigger_only
            .triggers
            .push(native_stream_types::NativeTrigger {
                t_us: 10_000,
                id: 7,
                rising: true,
            });
        preview.update(&trigger_only).unwrap();
        assert_eq!(preview.frame().unwrap().pixels, vec![0]);
        assert_eq!(preview.stats().sensor_clock_us, Some(10_000));
        assert_eq!(trigger_only.triggers.len(), 1);
    }

    #[test]
    fn late_split_batches_cannot_repopulate_expired_ring_slots() {
        let mut preview = NativePreview::new(1, 1, 10).unwrap();
        preview
            .update(&batch(vec![event(1, 0, 0, true)], 20_000))
            .unwrap();
        preview
            .update(&batch(vec![event(2, 0, 0, true)], 20_000))
            .unwrap();
        assert_eq!(preview.frame().unwrap().pixels, vec![0]);
        preview
            .update(&batch(vec![event(20_000, 0, 0, false)], 20_000))
            .unwrap();
        assert_eq!(preview.frame().unwrap().pixels, vec![2]);
    }

    #[test]
    fn future_event_rejection_preserves_pixels_and_counters() {
        let mut preview = NativePreview::new(1, 1, 10).unwrap();
        preview
            .update(&batch(vec![event(1, 0, 0, true)], 1))
            .unwrap();
        let before = preview.stats();
        assert!(
            preview
                .update(&batch(
                    vec![event(2, 0, 0, false), event(4, 0, 0, false)],
                    3
                ))
                .is_err()
        );
        let after = preview.stats();
        assert_eq!(after.events_processed, before.events_processed);
        assert_eq!(after.batches_processed, before.batches_processed);
        assert_eq!(after.sensor_clock_us, before.sensor_clock_us);
        assert_eq!(preview.frame().unwrap().pixels, vec![1]);
    }

    #[test]
    fn preview_preserves_sensor_timestamps_at_the_uint64_boundary() {
        let mut preview = NativePreview::new(2, 1, 10).unwrap();
        preview
            .update(&batch(
                vec![
                    event(u64::MAX - 1, 0, 0, true),
                    event(u64::MAX, 1, 0, false),
                ],
                u64::MAX,
            ))
            .unwrap();
        let frame = preview.frame().unwrap();
        assert_eq!(frame.sensor_clock_us, u64::MAX);
        assert_eq!(frame.pixels, vec![1, 2]);
    }

    #[test]
    fn optimized_histograms_match_a_direct_sensor_window_reference() {
        let mut preview = NativePreview::new(1_281, 721, 10).unwrap();
        let mut history = Vec::new();
        for round in 0..24_u64 {
            let clock = round * 2_500 + 2_499;
            let events = (0..1_000_u64)
                .map(|index| {
                    event(
                        round * 2_500 + index * 2,
                        ((index * 71) % 1_281) as u16,
                        ((index * 103) % 721) as u16,
                        (index + round).is_multiple_of(3),
                    )
                })
                .collect::<Vec<_>>();
            history.extend(events.iter().copied());
            preview.update(&batch(events, clock)).unwrap();
            let frame = preview.frame().unwrap();
            let oldest_bucket = (clock / 1_000).saturating_sub(9);
            let mut counts = vec![0_i64; frame.pixels.len()];
            for event in history
                .iter()
                .filter(|event| event.t_us / 1_000 >= oldest_bucket)
            {
                let x = u64::from(event.x) * u64::from(frame.width) / 1_281;
                let y = u64::from(event.y) * u64::from(frame.height) / 721;
                counts[(y * u64::from(frame.width) + x) as usize] += if event.on { 1 } else { -1 };
            }
            for (pixel, count) in frame.pixels.iter().zip(counts) {
                assert_eq!(
                    *pixel,
                    if count > 0 {
                        1
                    } else if count < 0 {
                        2
                    } else {
                        0
                    }
                );
            }
        }
    }

    #[test]
    fn cache_block_render_preserves_saturated_polarity_counts() {
        let mut preview =
            NativePreview::new_with_config(1, 1, 10, PreviewConfig::wire(PreviewAccumulator::Cpu))
                .unwrap();
        preview.update(&batch(Vec::new(), 0)).unwrap();
        preview.positive.fill(u32::MAX);
        preview.negative.fill(u32::MAX);
        assert_eq!(preview.frame().unwrap().pixels, vec![0]);
        preview.negative[9] -= 1;
        assert_eq!(preview.frame().unwrap().pixels, vec![1]);
    }

    #[test]
    fn full_downscaled_frame_is_covered_by_sensor_coordinates() {
        let sensor_width = 1_281_u32;
        let sensor_height = 721_u32;
        let mut preview = NativePreview::new(sensor_width, sensor_height, 1).unwrap();
        let (width, height) = preview.dimensions();
        assert_eq!((width, height), (640, 360));
        let mut events = Vec::with_capacity((width * height) as usize);
        for output_y in 0..height {
            let sensor_y = (u64::from(output_y) * u64::from(sensor_height) + u64::from(height) - 1)
                / u64::from(height);
            for output_x in 0..width {
                let sensor_x = (u64::from(output_x) * u64::from(sensor_width) + u64::from(width)
                    - 1)
                    / u64::from(width);
                events.push(event(0, sensor_x as u16, sensor_y as u16, true));
            }
        }
        let split = MAX_NATIVE_BATCH_EVENTS;
        let remaining = events.split_off(split);
        preview.update(&batch(events, 0)).unwrap();
        preview.update(&batch(remaining, 0)).unwrap();
        let output = preview.frame().unwrap();
        assert!(output.pixels.iter().all(|pixel| *pixel == 1));
        assert_eq!(output.pixels.len(), (width * height) as usize);
        assert!(width <= WIRE_PREVIEW_MAX_EDGE && height <= WIRE_PREVIEW_MAX_EDGE);
    }

    #[test]
    fn full_resolution_frame_is_covered_by_sensor_coordinates() {
        let sensor_width = 1_280_u32;
        let sensor_height = 720_u32;
        let mut preview =
            NativePreview::new_full_resolution(sensor_width, sensor_height, 1).unwrap();
        let (width, height) = preview.dimensions();
        assert_eq!((width, height), (sensor_width, sensor_height));
        let mut events = Vec::with_capacity((width * height) as usize);
        for y in 0..height {
            for x in 0..width {
                events.push(event(0, x as u16, y as u16, true));
            }
        }
        let mut remaining = events.split_off(MAX_NATIVE_BATCH_EVENTS);
        preview.update(&batch(events, 0)).unwrap();
        while !remaining.is_empty() {
            let split = remaining.len().min(MAX_NATIVE_BATCH_EVENTS);
            let next = remaining.split_off(split);
            preview.update(&batch(remaining, 0)).unwrap();
            remaining = next;
        }
        let output = preview.frame().unwrap();
        assert!(output.pixels.iter().all(|pixel| *pixel == 1));
        assert_eq!(output.pixels.len(), 1_280 * 720);
        assert_eq!(output.width, 1_280);
        assert_eq!(output.height, 720);
        assert_eq!(output.sensor_width, 1_280);
        assert_eq!(output.sensor_height, 720);
    }

    #[test]
    fn full_resolution_preview_preserves_identity_pixel_mapping() {
        let mut preview = NativePreview::new_full_resolution(1_280, 720, 10).unwrap();
        let input = batch(
            vec![
                event(1, 0, 0, true),
                event(2, 1_279, 0, false),
                event(3, 0, 719, true),
                event(4, 1_279, 719, false),
                event(5, 640, 360, true),
            ],
            5,
        );
        preview.update(&input).unwrap();
        let output = preview.frame().unwrap();
        assert_eq!(output.pixels[0], 1);
        assert_eq!(output.pixels[1_279], 2);
        assert_eq!(output.pixels[719 * 1_280], 1);
        assert_eq!(output.pixels[719 * 1_280 + 1_279], 2);
        assert_eq!(output.pixels[360 * 1_280 + 640], 1);
    }

    #[test]
    fn maximum_geometry_accepts_sparse_and_dense_batches_with_bounded_memory() {
        let mut preview = NativePreview::new(8_000, 8_000, 10_000).unwrap();
        assert_eq!(preview.dimensions(), (640, 640));
        let sparse = batch(
            vec![
                event(0, 0, 0, true),
                event(1, 7_999, 0, true),
                event(2, 0, 7_999, false),
                event(3, 7_999, 7_999, false),
            ],
            3,
        );
        preview.update(&sparse).unwrap();
        let sparse_frame = preview.frame().unwrap();
        assert_eq!(sparse_frame.pixels[0], 1);
        assert_eq!(sparse_frame.pixels[639], 1);
        assert_eq!(sparse_frame.pixels[639 * 640], 2);
        assert_eq!(sparse_frame.pixels[640 * 640 - 1], 2);
        let dense_events = (0..MAX_NATIVE_BATCH_EVENTS)
            .map(|_| event(4, 7_999, 7_999, true))
            .collect();
        preview.update(&batch(dense_events, 4)).unwrap();
        let dense_frame = preview.frame().unwrap();
        assert_eq!(dense_frame.pixels[640 * 640 - 1], 1);
        assert_eq!(dense_frame.sensor_width, 8_000);
        assert_eq!(dense_frame.sensor_height, 8_000);
        assert_eq!(
            preview.stats().events_processed,
            4 + MAX_NATIVE_BATCH_EVENTS as u64
        );
        assert!(
            preview.retained_bytes() + dense_frame.retained_bytes() <= MAX_PREVIEW_MEMORY_BYTES
        );
    }

    #[test]
    fn exact_capacity_accounting_includes_vec_capacity_and_frame_bytes() {
        let mut preview = NativePreview::new(8_000, 8_000, 10_000).unwrap();
        preview.update(&batch(Vec::new(), 0)).unwrap();
        let output = preview.frame().unwrap();
        let actual = size_of::<NativePreview>()
            + preview
                .x_cells
                .capacity()
                .saturating_mul(size_of::<usize>())
            + preview
                .y_offsets
                .capacity()
                .saturating_mul(size_of::<usize>())
            + preview.positive.capacity().saturating_mul(size_of::<u32>())
            + preview.negative.capacity().saturating_mul(size_of::<u32>())
            + output.retained_bytes();
        assert_eq!(preview.retained_bytes(), actual - output.retained_bytes());
        assert_eq!(actual, preview.retained_bytes() + output.retained_bytes());
        assert!(actual <= MAX_PREVIEW_MEMORY_BYTES);
        assert_eq!(
            preview.stats().retained_capacity_bytes,
            preview.retained_bytes()
        );
    }

    #[test]
    fn invalid_batches_are_transactional_and_reset_accepts_a_new_sensor_clock() {
        let mut preview = NativePreview::new(4, 4, 10).unwrap();
        let valid = batch(vec![event(100, 1, 1, true)], 100);
        preview.update(&valid).unwrap();
        let before = preview.stats();
        let regressed_clock = batch(Vec::new(), 99);
        assert!(preview.update(&regressed_clock).is_err());
        let regressed_event = batch(vec![event(99, 2, 2, false)], 101);
        assert!(preview.update(&regressed_event).is_err());
        let bad_coordinate = batch(vec![event(101, 4, 0, false)], 101);
        assert!(preview.update(&bad_coordinate).is_err());
        let after = preview.stats();
        assert_eq!(after.batches_processed, before.batches_processed);
        assert_eq!(after.events_processed, before.events_processed);
        assert_eq!(after.sensor_clock_us, before.sensor_clock_us);
        assert_eq!(preview.frame().unwrap().pixels[5], 1);
        preview.reset();
        assert!(preview.frame().is_err());
        preview
            .update(&batch(vec![event(1, 2, 2, false)], 1))
            .unwrap();
        let after_reset = preview.frame().unwrap();
        assert_eq!(after_reset.sequence, 2);
        assert_eq!(after_reset.sensor_clock_us, 1);
        assert_eq!(after_reset.pixels[10], 2);
        assert_eq!(
            preview.stats().batches_processed,
            before.batches_processed + 1
        );
    }

    #[test]
    fn accumulation_changes_clear_counts_and_invalid_values_leave_state_untouched() {
        let mut preview = NativePreview::new(1, 1, 10).unwrap();
        preview
            .update(&batch(vec![event(5, 0, 0, true)], 5))
            .unwrap();
        assert!(preview.set_accumulation_ms(0).is_err());
        assert_eq!(preview.stats().accumulation_ms, 10);
        assert_eq!(preview.frame().unwrap().pixels, vec![1]);
        preview.set_accumulation_ms(20).unwrap();
        assert_eq!(preview.stats().accumulation_ms, 20);
        assert_eq!(preview.frame().unwrap().pixels, vec![0]);
        assert!(
            preview
                .set_accumulation_ms(MAX_ACCUMULATION_MS + 1)
                .is_err()
        );
    }

    #[test]
    fn constructor_rejects_invalid_geometry_and_accumulation() {
        assert!(NativePreview::new(0, 1, 1).is_err());
        assert!(NativePreview::new(MAX_SENSOR_DIMENSION + 1, 1, 1).is_err());
        assert!(NativePreview::new(8_001, 8_000, 1).is_err());
        assert!(NativePreview::new(1, 1, 0).is_err());
        assert!(NativePreview::new(1, 1, MAX_ACCUMULATION_MS + 1).is_err());
    }

    #[test]
    fn wire_and_full_resolution_constructors_report_distinct_dimensions() {
        let wire = NativePreview::new(1_280, 720, 10).unwrap();
        assert_eq!(wire.dimensions(), (640, 360));
        let full = NativePreview::new_full_resolution(1_280, 720, 10).unwrap();
        assert_eq!(full.dimensions(), (1_280, 720));
        assert_eq!(full.memory_limit_bytes(), MAX_PREVIEW_MEMORY_BYTES);
    }

    #[test]
    fn full_resolution_memory_accounting_covers_histograms_frame_and_rgba() {
        let mut preview = full_preview_with(PreviewAccumulator::Cpu, 1_280, 720, 10);
        preview.update(&batch(Vec::new(), 0)).unwrap();
        let output = preview.frame().unwrap();
        let cells = 1_280 * 720;
        let histogram_bytes = cells * PREVIEW_TIME_BUCKETS * size_of::<u32>() * 2;
        let rgba_bytes = cells * 4;
        assert!(preview.retained_bytes() >= histogram_bytes);
        assert!(preview.retained_bytes() + output.retained_bytes() <= MAX_PREVIEW_MEMORY_BYTES);
        assert!(preview.retained_bytes() + rgba_bytes <= MAX_PREVIEW_MEMORY_BYTES);
        assert_eq!(output.pixels.len(), cells);
        assert_eq!(
            preview.stats().maximum_frame_bytes,
            cells + size_of::<NativePreviewFrame>()
        );
    }

    #[test]
    fn full_hd_resolution_fits_the_explicit_preview_memory_bound() {
        let mut preview = NativePreview::new_full_resolution(1_920, 1_080, 10).unwrap();
        assert_eq!(preview.dimensions(), (1_920, 1_080));
        preview.update(&batch(Vec::new(), 0)).unwrap();
        let output = preview.frame().unwrap();
        assert_eq!(output.pixels.len(), 1_920 * 1_080);
        assert!(preview.retained_bytes() + output.retained_bytes() <= MAX_PREVIEW_MEMORY_BYTES);
        let rgba_bytes = 1_920 * 1_080 * 4;
        assert!(preview.retained_bytes() + rgba_bytes <= MAX_PREVIEW_MEMORY_BYTES);
        eprintln!(
            "NATIVE_PREVIEW_FULL_HD width=1920 height=1080 retained_bytes={} frame_bytes={} rgba_bytes={} limit_bytes={}",
            preview.retained_bytes(),
            output.retained_bytes(),
            rgba_bytes,
            MAX_PREVIEW_MEMORY_BYTES
        );
    }

    #[test]
    fn memory_limit_downscales_full_resolution_without_losing_aspect() {
        let limit = 8 * 1024 * 1024;
        let config = PreviewConfig {
            resolution: PreviewResolution::Sensor,
            accumulator: PreviewAccumulator::Cpu,
            memory_limit_bytes: limit,
        };
        let mut preview = NativePreview::new_with_config(3_840, 2_160, 10, config).unwrap();
        let (width, height) = preview.dimensions();
        assert!(width < 3_840 && height < 2_160);
        let aspect = f64::from(width) / f64::from(height);
        assert!((aspect - 16.0 / 9.0).abs() < 0.02);
        preview.update(&batch(Vec::new(), 0)).unwrap();
        let output = preview.frame().unwrap();
        assert!(preview.retained_bytes() + output.retained_bytes() <= limit);
        assert!(preview.retained_bytes() <= limit);
        preview
            .update(&batch(
                vec![event(1, 0, 0, true), event(2, 3_839, 2_159, false)],
                2,
            ))
            .unwrap();
        let corners = preview.frame().unwrap();
        assert_eq!(corners.pixels[0], 1);
        assert_eq!(corners.pixels[corners.pixels.len() - 1], 2);
        assert!(preview.retained_bytes() + corners.retained_bytes() <= limit);
    }

    #[test]
    fn tiny_memory_limit_rejects_even_the_smallest_preview() {
        let config = PreviewConfig {
            resolution: PreviewResolution::Sensor,
            accumulator: PreviewAccumulator::Cpu,
            memory_limit_bytes: 1024,
        };
        assert!(NativePreview::new_with_config(1_280, 720, 10, config).is_err());
        let too_large = PreviewConfig {
            memory_limit_bytes: MAX_PREVIEW_MEMORY_BYTES + 1,
            ..PreviewConfig::full_resolution(PreviewAccumulator::Cpu)
        };
        assert!(NativePreview::new_with_config(1_280, 720, 10, too_large).is_err());
        let zero_edge = PreviewConfig {
            resolution: PreviewResolution::LongestEdge(0),
            ..PreviewConfig::full_resolution(PreviewAccumulator::Cpu)
        };
        assert!(NativePreview::new_with_config(1_280, 720, 10, zero_edge).is_err());
    }

    #[test]
    fn latest_slot_replaces_latest_tracks_capacity_and_rejects_after_close() {
        let slot = LatestSlot::new();
        let first = frame(1, vec![1, 2, 3]);
        assert!(slot.publish(first).unwrap().is_none());
        let second = frame(2, vec![4, 5, 6, 7]);
        let second_bytes = second.retained_bytes();
        assert_eq!(slot.publish(second).unwrap().unwrap().sequence, 1);
        let counters = slot.counters();
        assert_eq!(counters.publications, 2);
        assert_eq!(counters.replacements, 1);
        assert_eq!(counters.pending_items, 1);
        assert_eq!(counters.pending_bytes, second_bytes);
        assert_eq!(slot.wait_take().unwrap().sequence, 2);
        assert_eq!(slot.counters().pending_bytes, 0);
        slot.close();
        let rejected = slot.publish(frame(3, vec![8])).unwrap_err();
        assert_eq!(rejected.sequence, 3);
        assert!(slot.counters().closed);
    }

    #[test]
    fn latest_slot_shares_the_original_arc_batch_and_accounts_backing_capacity() {
        let mut events = Vec::with_capacity(16);
        events.push(event(3, 1, 1, true));
        let shared = Arc::new(batch(events, 3));
        let original_address = Arc::as_ptr(&shared);
        let expected_bytes = shared.retained_bytes();
        let slot = LatestSlot::new();
        slot.publish(Arc::clone(&shared)).unwrap();
        assert_eq!(Arc::strong_count(&shared), 2);
        assert_eq!(slot.counters().pending_bytes, expected_bytes);
        let taken = slot.take().unwrap();
        assert!(Arc::ptr_eq(&shared, &taken));
        assert_eq!(Arc::as_ptr(&taken), original_address);
        assert_eq!(slot.counters().pending_bytes, 0);
    }

    #[test]
    fn publish_before_wait_is_sticky_and_barrier_race_delivers_one_item() {
        let slot = LatestSlot::new();
        slot.publish(frame(1, vec![1])).unwrap();
        assert_eq!(slot.wait_take().unwrap().sequence, 1);

        let slot = Arc::new(LatestSlot::<NativePreviewFrame>::new());
        let barrier = Arc::new(Barrier::new(2));
        let waiter_slot = Arc::clone(&slot);
        let waiter_barrier = Arc::clone(&barrier);
        let waiter = thread::spawn(move || {
            waiter_barrier.wait();
            waiter_slot.wait_take().unwrap().sequence
        });
        barrier.wait();
        slot.publish(frame(2, vec![2])).unwrap();
        assert_eq!(waiter.join().unwrap(), 2);
        assert_eq!(slot.counters().takes, 1);
    }

    #[test]
    fn close_wakes_a_consumer_waiting_on_the_sticky_predicate() {
        let slot = Arc::new(LatestSlot::<NativePreviewFrame>::new());
        let waiter_slot = Arc::clone(&slot);
        let barrier = Arc::new(Barrier::new(2));
        let waiter_barrier = Arc::clone(&barrier);
        let waiter = thread::spawn(move || {
            waiter_barrier.wait();
            waiter_slot.wait_take()
        });
        barrier.wait();
        let mut state = slot.lock_state();
        while state.waiting_consumers == 0 {
            state = slot
                .shared
                .changed
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        drop(state);
        slot.close();
        assert!(waiter.join().unwrap().is_none());
        assert!(slot.counters().closed);
        assert_eq!(slot.counters().waiting_consumers, 0);
    }

    #[test]
    fn production_preview_reports_ingress_rate_and_frame_render_cost() {
        let mut preview = NativePreview::new_full_resolution(1_280, 720, 100).unwrap();
        let repetitions = 6_u64;
        let inputs = synthetic_batches(repetitions);
        let measured_events = inputs
            .iter()
            .map(|input| input.events.len() as u64)
            .sum::<u64>();
        let update_started = Instant::now();
        for input in &inputs {
            preview.update(input).unwrap();
        }
        let update_elapsed = update_started.elapsed();
        let render_started = Instant::now();
        let rendered = preview.frame().unwrap();
        let render_elapsed = render_started.elapsed();
        let events_per_second = measured_events as f64 / update_elapsed.as_secs_f64();
        let last_sensor_clock_us =
            (repetitions - 1) * 10_000 + (MAX_NATIVE_BATCH_EVENTS as u64 - 1) / 20;
        let (width, height) = preview.dimensions();
        eprintln!(
            "NATIVE_PREVIEW_MEASURE backend={:?} width={width} height={height} gpu_bytes={} events={} sensor_clock_us={} update_ms={:.3} events_per_sec={:.0} render_ms={:.3} frame_bytes={} retained_bytes={} max_bytes={}",
            preview.accumulator(),
            preview.gpu_retained_bytes(),
            measured_events,
            last_sensor_clock_us,
            update_elapsed.as_secs_f64() * 1_000.0,
            events_per_second,
            render_elapsed.as_secs_f64() * 1_000.0,
            rendered.pixels.len(),
            preview.retained_bytes(),
            MAX_PREVIEW_MEMORY_BYTES,
        );
        assert_eq!(preview.stats().events_processed, measured_events);
        assert_eq!(preview.stats().sensor_clock_us, Some(last_sensor_clock_us));
        assert_eq!(preview.stats().frames_built, 1);
        assert_eq!(rendered.pixels.len(), 1_280 * 720);
        assert!(preview.retained_bytes() + rendered.retained_bytes() <= MAX_PREVIEW_MEMORY_BYTES);
    }

    #[test]
    fn metal_accumulation_matches_cpu_for_empty_and_mixed_polarity_batches() {
        let mut cpu = preview_with(PreviewAccumulator::Cpu, 8, 4, 10);
        let mut metal = preview_with(PreviewAccumulator::Metal, 8, 4, 10);
        assert_metal_or_fallback(&metal);
        assert_accumulators_match(&mut cpu, &mut metal, &[], 0);
        let mixed = vec![
            event(100, 0, 0, true),
            event(100, 0, 0, true),
            event(100, 0, 0, false),
            event(400, 7, 3, false),
            event(500, 7, 3, true),
            event(800, 3, 2, true),
        ];
        assert_accumulators_match(&mut cpu, &mut metal, &mixed, 800);
        assert_accumulators_match(&mut cpu, &mut metal, &[], 1_500);
        let later = vec![
            event(1_600, 0, 0, false),
            event(1_600, 0, 0, false),
            event(1_700, 7, 3, true),
        ];
        assert_accumulators_match(&mut cpu, &mut metal, &later, 1_700);
    }

    #[test]
    fn metal_accumulation_matches_cpu_at_full_1280x720_resolution() {
        let mut cpu = full_preview_with(PreviewAccumulator::Cpu, 1_280, 720, 10);
        let mut metal = full_preview_with(PreviewAccumulator::Metal, 1_280, 720, 10);
        assert_metal_or_fallback(&metal);
        let events = (0..60_000_u64)
            .map(|index| {
                event(
                    index / 20,
                    ((index * 7_919) % 1_280) as u16,
                    ((index * 104_729) % 720) as u16,
                    index % 3 == 0,
                )
            })
            .collect::<Vec<_>>();
        let sensor_clock_us = events.last().unwrap().t_us;
        assert_accumulators_match(&mut cpu, &mut metal, &events, sensor_clock_us);
        assert!(metal.gpu_retained_bytes() <= MAX_PREVIEW_MEMORY_BYTES);
        assert!(metal.retained_bytes() + metal.gpu_retained_bytes() <= MAX_PREVIEW_MEMORY_BYTES);
    }

    #[test]
    fn metal_full_resolution_preview_accounts_gpu_and_cpu_memory() {
        let mut preview = full_preview_with(PreviewAccumulator::Metal, 1_280, 720, 10);
        if preview.accumulator() != PreviewAccumulator::Metal {
            return;
        }
        preview
            .update(&batch(
                vec![event(0, 0, 0, true), event(1, 1_279, 719, false)],
                1,
            ))
            .unwrap();
        let output = preview.frame().unwrap();
        assert!(preview.gpu_retained_bytes() > 0);
        assert!(preview.gpu_retained_bytes() <= MAX_PREVIEW_MEMORY_BYTES);
        assert!(
            preview.retained_bytes() + preview.gpu_retained_bytes() + output.retained_bytes()
                <= MAX_PREVIEW_MEMORY_BYTES
        );
        eprintln!(
            "NATIVE_PREVIEW_METAL_MEMORY width=1280 height=720 cpu_bytes={} gpu_bytes={} frame_bytes={} limit_bytes={}",
            preview.retained_bytes(),
            preview.gpu_retained_bytes(),
            output.retained_bytes(),
            MAX_PREVIEW_MEMORY_BYTES
        );
    }

    #[test]
    fn metal_accumulation_matches_cpu_at_the_uint64_timestamp_boundary() {
        let mut cpu = preview_with(PreviewAccumulator::Cpu, 2, 1, 10);
        let mut metal = preview_with(PreviewAccumulator::Metal, 2, 1, 10);
        assert_metal_or_fallback(&metal);
        assert_accumulators_match(
            &mut cpu,
            &mut metal,
            &[
                event(u64::MAX - 1, 0, 0, true),
                event(u64::MAX, 1, 0, false),
            ],
            u64::MAX,
        );
    }

    #[test]
    fn metal_accumulation_matches_cpu_across_bucket_and_ring_advances() {
        let mut cpu = preview_with(PreviewAccumulator::Cpu, 4, 4, 10);
        let mut metal = preview_with(PreviewAccumulator::Metal, 4, 4, 10);
        assert_metal_or_fallback(&metal);
        assert_accumulators_match(&mut cpu, &mut metal, &[event(999, 0, 0, true)], 999);
        assert_accumulators_match(&mut cpu, &mut metal, &[event(1_000, 0, 0, false)], 1_000);
        assert_accumulators_match(
            &mut cpu,
            &mut metal,
            &[
                event(4_999, 1, 1, true),
                event(5_000, 1, 1, false),
                event(5_001, 2, 2, true),
            ],
            5_001,
        );
        assert_accumulators_match(&mut cpu, &mut metal, &[], 10_000);
        assert_accumulators_match(&mut cpu, &mut metal, &[event(10_500, 3, 3, false)], 11_000);
        assert_accumulators_match(&mut cpu, &mut metal, &[event(15_999, 0, 0, true)], 25_000);
        assert_accumulators_match(&mut cpu, &mut metal, &[], 35_000);
    }

    #[test]
    fn metal_accumulation_matches_cpu_when_accumulation_window_changes() {
        let mut cpu = preview_with(PreviewAccumulator::Cpu, 6, 4, 10);
        let mut metal = preview_with(PreviewAccumulator::Metal, 6, 4, 10);
        assert_metal_or_fallback(&metal);
        assert_accumulators_match(
            &mut cpu,
            &mut metal,
            &[event(500, 1, 1, true), event(900, 2, 2, false)],
            900,
        );
        cpu.set_accumulation_ms(20).unwrap();
        metal.set_accumulation_ms(20).unwrap();
        assert_accumulators_match(&mut cpu, &mut metal, &[event(1_000, 1, 1, true)], 1_000);
        assert_accumulators_match(&mut cpu, &mut metal, &[event(15_000, 2, 2, true)], 15_000);
        cpu.set_accumulation_ms(1).unwrap();
        metal.set_accumulation_ms(1).unwrap();
        assert_accumulators_match(&mut cpu, &mut metal, &[event(15_500, 0, 0, false)], 15_500);
        cpu.set_accumulation_ms(10).unwrap();
        metal.set_accumulation_ms(10).unwrap();
        assert_accumulators_match(&mut cpu, &mut metal, &[], 16_000);
        cpu.reset();
        metal.reset();
        assert!(cpu.frame().is_err());
        assert!(metal.frame().is_err());
        assert_accumulators_match(&mut cpu, &mut metal, &[event(1, 0, 0, false)], 1);
    }

    #[test]
    fn metal_accumulation_matches_cpu_for_sensor_coordinate_downscaling() {
        let mut cpu = preview_with(PreviewAccumulator::Cpu, 1_281, 721, 10);
        let mut metal = preview_with(PreviewAccumulator::Metal, 1_281, 721, 10);
        assert_metal_or_fallback(&metal);
        for split in 0..3_u64 {
            let events = (0..50_000_u64)
                .map(|index| {
                    let absolute = split * 50_000 + index;
                    event(
                        absolute / 40,
                        ((absolute * 7_919) % 1_281) as u16,
                        ((absolute * 104_729) % 721) as u16,
                        absolute % 3 == 0,
                    )
                })
                .collect::<Vec<_>>();
            let sensor_clock_us = events.last().unwrap().t_us;
            assert_accumulators_match(&mut cpu, &mut metal, &events, sensor_clock_us);
        }
        assert_accumulators_match(
            &mut cpu,
            &mut metal,
            &[event(4_000, 0, 0, true), event(4_001, 1_280, 720, false)],
            4_001,
        );
        assert_accumulators_match(&mut cpu, &mut metal, &[], 20_000);
    }

    #[test]
    fn gpu_buffer_budget_shortfall_selects_cpu_fallback() {
        let config = PreviewConfig {
            resolution: PreviewResolution::LongestEdge(WIRE_PREVIEW_MAX_EDGE),
            accumulator: PreviewAccumulator::Metal,
            memory_limit_bytes: 19 * 1024 * 1024,
        };
        let mut preview = NativePreview::new_with_config(1_280, 720, 10, config).unwrap();
        assert_eq!(preview.dimensions(), (640, 360));
        assert_eq!(preview.accumulator(), PreviewAccumulator::Cpu);
        assert_eq!(preview.gpu_retained_bytes(), 0);
        assert!(preview.retained_bytes() <= 19 * 1024 * 1024);
        preview
            .update(&batch(vec![event(0, 1_279, 719, true)], 0))
            .unwrap();
        assert_eq!(preview.frame().unwrap().pixels[359 * 640 + 639], 1);
    }
}
