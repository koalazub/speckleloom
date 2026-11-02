use std::mem::size_of;
use std::sync::{Arc, Mutex, OnceLock};

use metal::{
    Buffer, CommandQueue, CompileOptions, ComputePipelineState, Device, Library,
    MTLCommandBufferStatus, MTLResourceOptions, MTLSize, objc::rc::autoreleasepool,
};
use native_stream_types::{MAX_NATIVE_BATCH_EVENTS, NativeEvent};

const SHADER_SOURCE: &str = r#"
#include <metal_stdlib>
using namespace metal;

struct PreviewEvent {
    ulong t_us;
    ushort x;
    ushort y;
    uint on;
};

struct PreviewParameters {
    uint cells;
    uint bucket_count;
    uint event_count;
    uint clear_count;
    uint clear_all;
    uint clear_start_slot;
    uint reserved0;
    uint reserved1;
    ulong bucket_us;
    ulong window_start_us;
};

kernel void clear_preview_buckets(device uint *positive [[buffer(0)]],
                                  device uint *negative [[buffer(1)]],
                                  constant PreviewParameters &parameters [[buffer(2)]],
                                  uint index [[thread_position_in_grid]]) {
    if (index >= parameters.cells) {
        return;
    }
    for (uint step = 0; step < parameters.clear_count; ++step) {
        uint slot = parameters.clear_all != 0
            ? step
            : (parameters.clear_start_slot + step) % parameters.bucket_count;
        uint offset = slot * parameters.cells + index;
        positive[offset] = 0;
        negative[offset] = 0;
    }
}

kernel void accumulate_preview_events(device const PreviewEvent *events [[buffer(0)]],
                                      device atomic_uint *positive [[buffer(1)]],
                                      device atomic_uint *negative [[buffer(2)]],
                                      device const uint *x_cells [[buffer(3)]],
                                      device const uint *y_offsets [[buffer(4)]],
                                      constant PreviewParameters &parameters [[buffer(5)]],
                                      uint index [[thread_position_in_grid]]) {
    if (index >= parameters.event_count) {
        return;
    }
    PreviewEvent event = events[index];
    if (event.t_us < parameters.window_start_us) {
        return;
    }
    ulong bucket = event.t_us / parameters.bucket_us;
    ulong slot = bucket % ulong(parameters.bucket_count);
    uint histogram_index = uint(slot) * parameters.cells
        + y_offsets[event.y]
        + x_cells[event.x];
    device atomic_uint *counts = event.on != 0 ? positive : negative;
    uint expected = atomic_load_explicit(counts + histogram_index, memory_order_relaxed);
    while (expected != 0xffffffffu) {
        uint desired = expected + 1;
        if (atomic_compare_exchange_weak_explicit(counts + histogram_index,
                                                  &expected,
                                                  desired,
                                                  memory_order_relaxed,
                                                  memory_order_relaxed)) {
            break;
        }
    }
}

kernel void reduce_preview_frame(device const uint *positive [[buffer(0)]],
                                 device const uint *negative [[buffer(1)]],
                                 device uchar *pixels [[buffer(2)]],
                                 constant PreviewParameters &parameters [[buffer(3)]],
                                 uint index [[thread_position_in_grid]]) {
    if (index >= parameters.cells) {
        return;
    }
    long balance = 0;
    for (uint bucket = 0; bucket < parameters.bucket_count; ++bucket) {
        uint histogram_index = bucket * parameters.cells + index;
        balance += long(positive[histogram_index]) - long(negative[histogram_index]);
    }
    pixels[index] = balance > 0 ? uchar(1) : (balance < 0 ? uchar(2) : uchar(0));
}
"#;

const CLEAR_KERNEL: &str = "clear_preview_buckets";
const ACCUMULATE_KERNEL: &str = "accumulate_preview_events";
const REDUCE_KERNEL: &str = "reduce_preview_frame";
const SHARED_RESOURCE_OPTIONS: MTLResourceOptions = MTLResourceOptions::StorageModeShared;
const HISTOGRAM_RESOURCE_OPTIONS: MTLResourceOptions = MTLResourceOptions::StorageModePrivate;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MetalEvent {
    t_us: u64,
    x: u16,
    y: u16,
    on: u32,
}

const _: () = assert!(size_of::<MetalEvent>() == 16);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PreviewParameters {
    cells: u32,
    bucket_count: u32,
    event_count: u32,
    clear_count: u32,
    clear_all: u32,
    clear_start_slot: u32,
    reserved0: u32,
    reserved1: u32,
    bucket_us: u64,
    window_start_us: u64,
}

const _: () = assert!(size_of::<PreviewParameters>() == 48);

struct MetalContext {
    device: Device,
    clear_pipeline: ComputePipelineState,
    accumulate_pipeline: ComputePipelineState,
    reduce_pipeline: ComputePipelineState,
    clear_threads: u64,
    accumulate_threads: u64,
    reduce_threads: u64,
}

struct MetalCacheEntry {
    registry_id: u64,
    context: Result<Arc<MetalContext>, String>,
}

fn context_cache() -> &'static Mutex<Vec<MetalCacheEntry>> {
    static CONTEXTS: OnceLock<Mutex<Vec<MetalCacheEntry>>> = OnceLock::new();
    CONTEXTS.get_or_init(|| Mutex::new(Vec::new()))
}

pub(crate) fn available() -> bool {
    metal_context().is_ok()
}

fn metal_context() -> Result<Arc<MetalContext>, String> {
    let device =
        Device::system_default().ok_or_else(|| "no Metal device is available".to_owned())?;
    let registry_id = device.registry_id();
    let mut contexts = context_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(entry) = contexts
        .iter()
        .find(|entry| entry.registry_id == registry_id)
    {
        return entry.context.clone();
    }
    let context = build_context(device);
    contexts.push(MetalCacheEntry {
        registry_id,
        context: context.clone(),
    });
    context
}

fn build_context(device: Device) -> Result<Arc<MetalContext>, String> {
    autoreleasepool(|| {
        let library = device.new_library_with_source(SHADER_SOURCE, &CompileOptions::new())?;
        let clear_pipeline = build_pipeline(&device, &library, CLEAR_KERNEL)?;
        let accumulate_pipeline = build_pipeline(&device, &library, ACCUMULATE_KERNEL)?;
        let reduce_pipeline = build_pipeline(&device, &library, REDUCE_KERNEL)?;
        let clear_threads = pipeline_threads(&clear_pipeline);
        let accumulate_threads = pipeline_threads(&accumulate_pipeline);
        let reduce_threads = pipeline_threads(&reduce_pipeline);
        Ok(Arc::new(MetalContext {
            device,
            clear_pipeline,
            accumulate_pipeline,
            reduce_pipeline,
            clear_threads,
            accumulate_threads,
            reduce_threads,
        }))
    })
}

fn build_pipeline(
    device: &Device,
    library: &Library,
    name: &str,
) -> Result<ComputePipelineState, String> {
    let function = library.get_function(name, None)?;
    device.new_compute_pipeline_state_with_function(&function)
}

fn pipeline_threads(pipeline: &ComputePipelineState) -> u64 {
    pipeline.thread_execution_width().max(1)
}

pub(crate) fn estimated_allocated_bytes(
    sensor_width: u32,
    sensor_height: u32,
    width: u32,
    height: u32,
    bucket_count: usize,
) -> Option<usize> {
    let cells = (width as usize).checked_mul(height as usize)?;
    let histogram_entries = cells.checked_mul(bucket_count)?;
    let histogram_bytes = histogram_entries.checked_mul(size_of::<u32>())?;
    let event_bytes = MAX_NATIVE_BATCH_EVENTS.checked_mul(size_of::<MetalEvent>())?;
    let x_bytes = (sensor_width as usize).checked_mul(size_of::<u32>())?;
    let y_bytes = (sensor_height as usize).checked_mul(size_of::<u32>())?;
    histogram_bytes
        .checked_mul(2)?
        .checked_add(event_bytes)?
        .checked_add(x_bytes)?
        .checked_add(y_bytes)?
        .checked_add(cells)
}

pub(crate) struct MetalAccumulator {
    context: Arc<MetalContext>,
    queue: CommandQueue,
    positive: Buffer,
    negative: Buffer,
    events: Buffer,
    x_cells: Buffer,
    y_offsets: Buffer,
    pixels: Buffer,
    cells: u32,
    bucket_count: u32,
    bucket_us: u64,
    window_start_us: u64,
    current_bucket: u64,
    event_capacity: usize,
    event_count: usize,
    event_overflow: bool,
    histogram_bytes: usize,
    allocated_bytes: usize,
}

pub(crate) struct MetalAccumulatorConfiguration<'a> {
    pub(crate) sensor_width: u32,
    pub(crate) sensor_height: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) bucket_count: usize,
    pub(crate) x_cells: &'a [usize],
    pub(crate) y_offsets: &'a [usize],
    pub(crate) memory_limit_bytes: usize,
}

impl MetalAccumulator {
    pub(crate) fn new(configuration: MetalAccumulatorConfiguration<'_>) -> Result<Self, String> {
        let MetalAccumulatorConfiguration {
            sensor_width,
            sensor_height,
            width,
            height,
            bucket_count,
            x_cells,
            y_offsets,
            memory_limit_bytes,
        } = configuration;
        if x_cells.len() != sensor_width as usize || y_offsets.len() != sensor_height as usize {
            return Err("Metal preview coordinate mapping does not match the sensor".to_owned());
        }
        let cells = (width as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| "Metal preview cell count overflow".to_owned())?;
        let cells_u32 = u32::try_from(cells)
            .map_err(|_| "Metal preview cell count exceeds the scalar range".to_owned())?;
        let bucket_count_u32 = u32::try_from(bucket_count)
            .map_err(|_| "Metal preview bucket count exceeds the scalar range".to_owned())?;
        if x_cells.iter().any(|value| u32::try_from(*value).is_err())
            || y_offsets.iter().any(|value| u32::try_from(*value).is_err())
        {
            return Err("Metal preview coordinate mapping exceeds the scalar range".to_owned());
        }
        let histogram_entries = cells
            .checked_mul(bucket_count)
            .ok_or_else(|| "Metal preview histogram size overflow".to_owned())?;
        let histogram_bytes = histogram_entries
            .checked_mul(size_of::<u32>())
            .ok_or_else(|| "Metal preview histogram byte size overflow".to_owned())?;
        let event_capacity = MAX_NATIVE_BATCH_EVENTS;
        let event_bytes = event_capacity
            .checked_mul(size_of::<MetalEvent>())
            .ok_or_else(|| "Metal preview event buffer size overflow".to_owned())?;
        let x_bytes = x_cells
            .len()
            .checked_mul(size_of::<u32>())
            .ok_or_else(|| "Metal preview column mapping size overflow".to_owned())?;
        let y_bytes = y_offsets
            .len()
            .checked_mul(size_of::<u32>())
            .ok_or_else(|| "Metal preview row mapping size overflow".to_owned())?;
        let allocated_bytes = histogram_bytes
            .checked_mul(2)
            .and_then(|bytes| bytes.checked_add(event_bytes))
            .and_then(|bytes| bytes.checked_add(x_bytes))
            .and_then(|bytes| bytes.checked_add(y_bytes))
            .and_then(|bytes| bytes.checked_add(cells))
            .ok_or_else(|| "Metal preview buffer byte size overflow".to_owned())?;
        if allocated_bytes > memory_limit_bytes {
            return Err("Metal preview buffers exceed the memory limit".to_owned());
        }
        let context = metal_context()?;
        let device = &context.device;
        let positive = device.new_buffer(histogram_bytes as u64, HISTOGRAM_RESOURCE_OPTIONS);
        let negative = device.new_buffer(histogram_bytes as u64, HISTOGRAM_RESOURCE_OPTIONS);
        let events = device.new_buffer(event_bytes as u64, SHARED_RESOURCE_OPTIONS);
        let x_cells_buffer = device.new_buffer(x_bytes as u64, SHARED_RESOURCE_OPTIONS);
        let y_offsets_buffer = device.new_buffer(y_bytes as u64, SHARED_RESOURCE_OPTIONS);
        let pixels = device.new_buffer(cells as u64, SHARED_RESOURCE_OPTIONS);
        let shared_buffers = [&events, &x_cells_buffer, &y_offsets_buffer, &pixels];
        if shared_buffers
            .iter()
            .any(|buffer| buffer.contents().is_null())
        {
            return Err("Metal preview buffer allocation failed".to_owned());
        }
        let buffers = [
            &positive,
            &negative,
            &events,
            &x_cells_buffer,
            &y_offsets_buffer,
            &pixels,
        ];
        let expected_lengths = [
            histogram_bytes,
            histogram_bytes,
            event_bytes,
            x_bytes,
            y_bytes,
            cells,
        ];
        if buffers
            .iter()
            .zip(expected_lengths)
            .any(|(buffer, expected)| buffer.length() < expected as u64)
        {
            return Err("Metal preview buffer allocation is undersized".to_owned());
        }
        let allocated_bytes = buffers
            .iter()
            .map(|buffer| buffer.length() as usize)
            .sum::<usize>();
        if allocated_bytes > memory_limit_bytes {
            return Err("Metal preview buffers exceed the memory limit".to_owned());
        }
        let queue = device.new_command_queue();
        let accumulator = Self {
            context,
            queue,
            positive,
            negative,
            events,
            x_cells: x_cells_buffer,
            y_offsets: y_offsets_buffer,
            pixels,
            cells: cells_u32,
            bucket_count: bucket_count_u32,
            bucket_us: 1,
            window_start_us: 0,
            current_bucket: 0,
            event_capacity,
            event_count: 0,
            event_overflow: false,
            histogram_bytes,
            allocated_bytes,
        };
        if !accumulator.clear_counts() {
            return Err("Metal preview histograms could not be cleared".to_owned());
        }
        accumulator.write_mapping(&accumulator.x_cells, x_cells);
        accumulator.write_mapping(&accumulator.y_offsets, y_offsets);
        Ok(accumulator)
    }

    pub(crate) fn begin(&mut self, sensor_clock_us: u64, bucket_us: u64) {
        let current_bucket = sensor_clock_us / bucket_us;
        let oldest_bucket = current_bucket.saturating_sub(u64::from(self.bucket_count) - 1);
        self.bucket_us = bucket_us;
        self.window_start_us = oldest_bucket.saturating_mul(bucket_us);
        self.current_bucket = current_bucket;
        self.event_count = 0;
        self.event_overflow = false;
    }

    pub(crate) fn push_event(&mut self, event: NativeEvent) {
        if event.t_us < self.window_start_us {
            return;
        }
        if self.event_count >= self.event_capacity {
            self.event_overflow = true;
            return;
        }
        let packed = MetalEvent {
            t_us: event.t_us,
            x: event.x,
            y: event.y,
            on: u32::from(event.on),
        };
        unsafe {
            self.events
                .contents()
                .cast::<MetalEvent>()
                .add(self.event_count)
                .write(packed);
        }
        self.event_count += 1;
    }

    pub(crate) fn finish(&mut self, last_bucket: Option<u64>) -> Result<(), String> {
        if self.event_overflow {
            return Err("event batch exceeds the Metal preview limit".to_owned());
        }
        let advance = last_bucket.map_or(0, |last| {
            self.current_bucket
                .saturating_sub(last)
                .min(u64::from(self.bucket_count))
        });
        let clear_all = advance == u64::from(self.bucket_count);
        let clear_count = advance as u32;
        let clear_start_slot = match last_bucket {
            Some(last) if !clear_all && clear_count > 0 => {
                (last.saturating_add(1) % u64::from(self.bucket_count)) as u32
            }
            _ => 0,
        };
        if clear_count == 0 && self.event_count == 0 {
            return Ok(());
        }
        let parameters = PreviewParameters {
            cells: self.cells,
            bucket_count: self.bucket_count,
            event_count: self.event_count as u32,
            clear_count,
            clear_all: u32::from(clear_all),
            clear_start_slot,
            reserved0: 0,
            reserved1: 0,
            bucket_us: self.bucket_us,
            window_start_us: self.window_start_us,
        };
        autoreleasepool(|| {
            let command_buffer = self.queue.new_command_buffer();
            command_buffer.set_label("native preview accumulation");
            if clear_count > 0 {
                let encoder = command_buffer.new_compute_command_encoder();
                encoder.set_compute_pipeline_state(&self.context.clear_pipeline);
                encoder.set_buffer(0, Some(&*self.positive), 0);
                encoder.set_buffer(1, Some(&*self.negative), 0);
                encoder.set_bytes(
                    2,
                    size_of::<PreviewParameters>() as u64,
                    (&parameters as *const PreviewParameters).cast(),
                );
                encoder.dispatch_threads(
                    MTLSize::new(u64::from(self.cells), 1, 1),
                    MTLSize::new(self.context.clear_threads, 1, 1),
                );
                encoder.end_encoding();
            }
            if parameters.event_count > 0 {
                let encoder = command_buffer.new_compute_command_encoder();
                encoder.set_compute_pipeline_state(&self.context.accumulate_pipeline);
                encoder.set_buffer(0, Some(&*self.events), 0);
                encoder.set_buffer(1, Some(&*self.positive), 0);
                encoder.set_buffer(2, Some(&*self.negative), 0);
                encoder.set_buffer(3, Some(&*self.x_cells), 0);
                encoder.set_buffer(4, Some(&*self.y_offsets), 0);
                encoder.set_bytes(
                    5,
                    size_of::<PreviewParameters>() as u64,
                    (&parameters as *const PreviewParameters).cast(),
                );
                encoder.dispatch_threads(
                    MTLSize::new(u64::from(parameters.event_count), 1, 1),
                    MTLSize::new(self.context.accumulate_threads, 1, 1),
                );
                encoder.end_encoding();
            }
            command_buffer.commit();
            command_buffer.wait_until_completed();
            if command_buffer.status() != MTLCommandBufferStatus::Completed {
                return Err(format!(
                    "Metal preview accumulation failed: {:?}",
                    command_buffer.status()
                ));
            }
            Ok(())
        })
    }

    pub(crate) fn render(&self, pixels: &mut [u8]) -> Result<(), String> {
        if pixels.len() != self.cells as usize {
            return Err("Metal preview frame size does not match the accumulator".to_owned());
        }
        let parameters = PreviewParameters {
            cells: self.cells,
            bucket_count: self.bucket_count,
            event_count: 0,
            clear_count: 0,
            clear_all: 0,
            clear_start_slot: 0,
            reserved0: 0,
            reserved1: 0,
            bucket_us: 0,
            window_start_us: 0,
        };
        autoreleasepool(|| {
            let command_buffer = self.queue.new_command_buffer();
            command_buffer.set_label("native preview frame reduction");
            let encoder = command_buffer.new_compute_command_encoder();
            encoder.set_compute_pipeline_state(&self.context.reduce_pipeline);
            encoder.set_buffer(0, Some(&*self.positive), 0);
            encoder.set_buffer(1, Some(&*self.negative), 0);
            encoder.set_buffer(2, Some(&*self.pixels), 0);
            encoder.set_bytes(
                3,
                size_of::<PreviewParameters>() as u64,
                (&parameters as *const PreviewParameters).cast(),
            );
            encoder.dispatch_threads(
                MTLSize::new(u64::from(self.cells), 1, 1),
                MTLSize::new(self.context.reduce_threads, 1, 1),
            );
            encoder.end_encoding();
            command_buffer.commit();
            command_buffer.wait_until_completed();
            if command_buffer.status() != MTLCommandBufferStatus::Completed {
                return Err(format!(
                    "Metal preview frame reduction failed: {:?}",
                    command_buffer.status()
                ));
            }
            Ok(())
        })?;
        unsafe {
            std::ptr::copy_nonoverlapping(
                self.pixels.contents().cast::<u8>(),
                pixels.as_mut_ptr(),
                pixels.len(),
            );
        }
        Ok(())
    }

    pub(crate) fn clear_counts(&self) -> bool {
        let range = metal::NSRange::new(0, self.histogram_bytes as u64);
        autoreleasepool(|| {
            let command_buffer = self.queue.new_command_buffer();
            command_buffer.set_label("native preview histogram clear");
            let encoder = command_buffer.new_blit_command_encoder();
            encoder.fill_buffer(&self.positive, range, 0);
            encoder.fill_buffer(&self.negative, range, 0);
            encoder.end_encoding();
            command_buffer.commit();
            command_buffer.wait_until_completed();
            command_buffer.status() == MTLCommandBufferStatus::Completed
        })
    }

    pub(crate) fn allocated_bytes(&self) -> usize {
        self.allocated_bytes
    }

    #[cfg(test)]
    pub(crate) fn read_counts(&self) -> Result<(Vec<u32>, Vec<u32>), String> {
        let positive = self
            .context
            .device
            .new_buffer(self.histogram_bytes as u64, SHARED_RESOURCE_OPTIONS);
        let negative = self
            .context
            .device
            .new_buffer(self.histogram_bytes as u64, SHARED_RESOURCE_OPTIONS);
        if positive.contents().is_null() || negative.contents().is_null() {
            return Err("Metal preview count staging allocation failed".to_owned());
        }
        autoreleasepool(|| {
            let command_buffer = self.queue.new_command_buffer();
            command_buffer.set_label("native preview count readback");
            let encoder = command_buffer.new_blit_command_encoder();
            encoder.copy_from_buffer(&self.positive, 0, &positive, 0, self.histogram_bytes as u64);
            encoder.copy_from_buffer(&self.negative, 0, &negative, 0, self.histogram_bytes as u64);
            encoder.end_encoding();
            command_buffer.commit();
            command_buffer.wait_until_completed();
            if command_buffer.status() != MTLCommandBufferStatus::Completed {
                return Err("Metal preview count readback failed".to_owned());
            }
            Ok(())
        })?;
        let entries = self.histogram_bytes / size_of::<u32>();
        let mut positive_values = vec![0_u32; entries];
        let mut negative_values = vec![0_u32; entries];
        unsafe {
            std::ptr::copy_nonoverlapping(
                positive.contents().cast::<u32>(),
                positive_values.as_mut_ptr(),
                entries,
            );
            std::ptr::copy_nonoverlapping(
                negative.contents().cast::<u32>(),
                negative_values.as_mut_ptr(),
                entries,
            );
        }
        Ok((positive_values, negative_values))
    }

    fn write_mapping(&self, buffer: &Buffer, values: &[usize]) {
        let destination = buffer.contents().cast::<u32>();
        for (index, value) in values.iter().enumerate() {
            unsafe {
                destination.add(index).write(*value as u32);
            }
        }
    }
}
