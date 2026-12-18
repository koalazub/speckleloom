use std::{
    marker::PhantomData,
    mem::size_of,
    ptr::NonNull,
    sync::{Arc, Mutex, OnceLock},
};

use metal::{
    Buffer, CommandQueue, CompileOptions, ComputePipelineState, Device, Library,
    MTLCommandBufferStatus, MTLResourceOptions, MTLSize, NSRange, objc::rc::autoreleasepool,
};

use crate::error::MetalError;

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
pub(crate) struct MetalEvent {
    pub(crate) t_us: u64,
    pub(crate) x: u16,
    pub(crate) y: u16,
    pub(crate) on: u32,
}

const _: () = assert!(size_of::<MetalEvent>() == 16);

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct PreviewParameters {
    pub(crate) cells: u32,
    pub(crate) bucket_count: u32,
    pub(crate) event_count: u32,
    pub(crate) clear_count: u32,
    pub(crate) clear_all: u32,
    pub(crate) clear_start_slot: u32,
    pub(crate) reserved0: u32,
    pub(crate) reserved1: u32,
    pub(crate) bucket_us: u64,
    pub(crate) window_start_us: u64,
}

const _: () = assert!(size_of::<PreviewParameters>() == 48);

pub(crate) struct MetalContext {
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
    context: Arc<MetalContext>,
}

fn context_cache() -> &'static Mutex<Vec<MetalCacheEntry>> {
    static CONTEXTS: OnceLock<Mutex<Vec<MetalCacheEntry>>> = OnceLock::new();
    CONTEXTS.get_or_init(|| Mutex::new(Vec::new()))
}

pub(crate) fn context() -> Result<Arc<MetalContext>, MetalError> {
    let device = Device::system_default().ok_or_else(|| MetalError::Unavailable {
        detail: "no Metal device is available".to_owned(),
    })?;
    let registry_id = device.registry_id();
    {
        let contexts = match context_cache().lock() {
            Ok(contexts) => contexts,
            Err(poisoned) => {
                drop(poisoned);
                return Err(MetalError::ContextCachePoisoned);
            }
        };
        if let Some(entry) = contexts
            .iter()
            .find(|entry| entry.registry_id == registry_id)
        {
            return Ok(Arc::clone(&entry.context));
        }
    }
    let context = Arc::new(build_context(device)?);
    let mut contexts = match context_cache().lock() {
        Ok(contexts) => contexts,
        Err(poisoned) => {
            drop(poisoned);
            return Err(MetalError::ContextCachePoisoned);
        }
    };
    if let Some(entry) = contexts
        .iter()
        .find(|entry| entry.registry_id == registry_id)
    {
        return Ok(Arc::clone(&entry.context));
    }
    contexts.push(MetalCacheEntry {
        registry_id,
        context: Arc::clone(&context),
    });
    Ok(context)
}

fn build_context(device: Device) -> Result<MetalContext, MetalError> {
    autoreleasepool(|| {
        let library = device
            .new_library_with_source(SHADER_SOURCE, &CompileOptions::new())
            .map_err(|detail| MetalError::Unavailable { detail })?;
        let clear_pipeline = build_pipeline(&device, &library, CLEAR_KERNEL)?;
        let accumulate_pipeline = build_pipeline(&device, &library, ACCUMULATE_KERNEL)?;
        let reduce_pipeline = build_pipeline(&device, &library, REDUCE_KERNEL)?;
        let clear_threads = pipeline_threads(&clear_pipeline);
        let accumulate_threads = pipeline_threads(&accumulate_pipeline);
        let reduce_threads = pipeline_threads(&reduce_pipeline);
        Ok(MetalContext {
            device,
            clear_pipeline,
            accumulate_pipeline,
            reduce_pipeline,
            clear_threads,
            accumulate_threads,
            reduce_threads,
        })
    })
}

fn build_pipeline(
    device: &Device,
    library: &Library,
    name: &str,
) -> Result<ComputePipelineState, MetalError> {
    let function = library
        .get_function(name, None)
        .map_err(|detail| MetalError::Unavailable { detail })?;
    device
        .new_compute_pipeline_state_with_function(&function)
        .map_err(|detail| MetalError::Unavailable { detail })
}

fn pipeline_threads(pipeline: &ComputePipelineState) -> u64 {
    pipeline.thread_execution_width().max(1)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MetalBufferStorage {
    Shared,
    Private,
}

trait MetalPlain: Copy + 'static {}

impl MetalPlain for u8 {}
impl MetalPlain for u32 {}
impl MetalPlain for MetalEvent {}
impl MetalPlain for PreviewParameters {}

struct MetalBuffer {
    inner: Buffer,
    byte_len: usize,
    storage: MetalBufferStorage,
}

struct MetalByteView<'a> {
    buffer: &'a MetalBuffer,
    offset: usize,
    len: usize,
}

impl<'a> MetalByteView<'a> {
    fn new(buffer: &'a MetalBuffer, offset: usize, len: usize) -> Result<Self, MetalError> {
        buffer.shared_contents()?;
        let end = offset
            .checked_add(len)
            .ok_or(MetalError::BufferByteSizeOverflow)?;
        if end > buffer.byte_len {
            return Err(MetalError::AllocationUndersized);
        }
        Ok(Self {
            buffer,
            offset,
            len,
        })
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.len
    }

    #[cfg(test)]
    fn typed<T: MetalPlain>(
        &self,
        relative_offset: usize,
        element_count: usize,
    ) -> Result<MetalTypedView<'a, T>, MetalError> {
        let relative_len = element_count
            .checked_mul(size_of::<T>())
            .ok_or(MetalError::BufferByteSizeOverflow)?;
        let relative_end = relative_offset
            .checked_add(relative_len)
            .ok_or(MetalError::BufferByteSizeOverflow)?;
        if relative_end > self.len() {
            return Err(MetalError::AllocationUndersized);
        }
        let offset = self
            .offset
            .checked_add(relative_offset)
            .ok_or(MetalError::BufferByteSizeOverflow)?;
        MetalTypedView::new(self.buffer, offset, element_count)
    }

    fn read_into(&self, destination: &mut [u8]) -> Result<(), MetalError> {
        if destination.len() > self.len {
            return Err(MetalError::AllocationUndersized);
        }
        if destination.is_empty() {
            return Ok(());
        }
        let contents = self.buffer.shared_contents()?;
        let pointer = unsafe { contents.as_ptr().add(self.offset) };
        let source = unsafe { std::slice::from_raw_parts(pointer, destination.len()) };
        destination.copy_from_slice(source);
        Ok(())
    }
}

struct MetalTypedView<'a, T: MetalPlain> {
    bytes: MetalByteView<'a>,
    len: usize,
    _marker: PhantomData<T>,
}

impl<'a, T: MetalPlain> MetalTypedView<'a, T> {
    fn new(
        buffer: &'a MetalBuffer,
        byte_offset: usize,
        element_count: usize,
    ) -> Result<Self, MetalError> {
        let byte_len = element_count
            .checked_mul(size_of::<T>())
            .ok_or(MetalError::BufferByteSizeOverflow)?;
        let bytes = MetalByteView::new(buffer, byte_offset, byte_len)?;
        let contents = buffer.shared_contents()?;
        let base = contents.as_ptr().addr();
        let address = base
            .checked_add(byte_offset)
            .ok_or(MetalError::BufferByteSizeOverflow)?;
        let alignment = align_of::<T>();
        if !byte_offset.is_multiple_of(alignment) || !address.is_multiple_of(alignment) {
            return Err(MetalError::BufferAlignmentInvalid);
        }
        Ok(Self {
            bytes,
            len: element_count,
            _marker: PhantomData,
        })
    }

    fn write_all(&self, values: &[T]) -> Result<(), MetalError> {
        if values.len() > self.len {
            return Err(MetalError::AllocationUndersized);
        }
        if values.is_empty() {
            return Ok(());
        }
        let contents = self.bytes.buffer.shared_contents()?;
        let pointer = unsafe { contents.as_ptr().add(self.bytes.offset).cast::<T>() };
        let destination = unsafe { std::slice::from_raw_parts_mut(pointer, values.len()) };
        destination.copy_from_slice(values);
        Ok(())
    }

    #[cfg(test)]
    fn read_all(&self, destination: &mut [T]) -> Result<(), MetalError> {
        if destination.len() > self.len {
            return Err(MetalError::AllocationUndersized);
        }
        if destination.is_empty() {
            return Ok(());
        }
        let contents = self.bytes.buffer.shared_contents()?;
        let pointer = unsafe { contents.as_ptr().add(self.bytes.offset).cast::<T>() };
        let source = unsafe { std::slice::from_raw_parts(pointer, destination.len()) };
        destination.copy_from_slice(source);
        Ok(())
    }
}

impl MetalBuffer {
    fn new_shared(device: &Device, bytes: usize) -> Result<Self, MetalError> {
        let length = u64::try_from(bytes).map_err(buffer_size_error)?;
        let inner = device.new_buffer(length, SHARED_RESOURCE_OPTIONS);
        let buffer = Self::from_inner(inner, bytes, MetalBufferStorage::Shared)?;
        buffer.shared_contents()?;
        Ok(buffer)
    }

    fn new_private(device: &Device, bytes: usize) -> Result<Self, MetalError> {
        let length = u64::try_from(bytes).map_err(buffer_size_error)?;
        let inner = device.new_buffer(length, HISTOGRAM_RESOURCE_OPTIONS);
        Self::from_inner(inner, bytes, MetalBufferStorage::Private)
    }

    fn from_inner(
        inner: Buffer,
        requested: usize,
        storage: MetalBufferStorage,
    ) -> Result<Self, MetalError> {
        let byte_len = usize::try_from(inner.length()).map_err(buffer_size_error)?;
        if byte_len < requested {
            return Err(MetalError::AllocationUndersized);
        }
        Ok(Self {
            inner,
            byte_len,
            storage,
        })
    }

    fn shared_contents(&self) -> Result<NonNull<u8>, MetalError> {
        if self.storage != MetalBufferStorage::Shared {
            return Err(MetalError::BufferNotCpuAccessible);
        }
        let contents = self.inner.contents();
        NonNull::new(contents.cast::<u8>()).ok_or(MetalError::AllocationFailed)
    }

    fn raw(&self) -> &Buffer {
        &self.inner
    }

    fn byte_len(&self) -> usize {
        self.byte_len
    }

    fn bytes(&self, offset: usize, len: usize) -> Result<MetalByteView<'_>, MetalError> {
        MetalByteView::new(self, offset, len)
    }

    fn typed<T: MetalPlain>(
        &self,
        byte_offset: usize,
        element_count: usize,
    ) -> Result<MetalTypedView<'_, T>, MetalError> {
        MetalTypedView::new(self, byte_offset, element_count)
    }

    fn write_slice<T: MetalPlain>(
        &self,
        byte_offset: usize,
        values: &[T],
    ) -> Result<(), MetalError> {
        let relative_len = values
            .len()
            .checked_mul(size_of::<T>())
            .ok_or(MetalError::BufferByteSizeOverflow)?;
        let end = byte_offset
            .checked_add(relative_len)
            .ok_or(MetalError::BufferByteSizeOverflow)?;
        if end > self.byte_len() {
            return Err(MetalError::AllocationUndersized);
        }
        self.typed::<T>(byte_offset, values.len())?
            .write_all(values)
    }

    fn write_u32_slice(&self, values: &[u32]) -> Result<(), MetalError> {
        self.write_slice(0, values)
    }

    fn write_event(&self, index: usize, event: MetalEvent) -> Result<(), MetalError> {
        let offset = index
            .checked_mul(size_of::<MetalEvent>())
            .ok_or(MetalError::EventBufferSizeOverflow)?;
        let end = offset
            .checked_add(size_of::<MetalEvent>())
            .ok_or(MetalError::EventBufferSizeOverflow)?;
        if end > self.byte_len() {
            return Err(MetalError::AllocationUndersized);
        }
        self.write_slice(offset, std::slice::from_ref(&event))
    }

    fn copy_bytes_to(&self, destination: &mut [u8]) -> Result<(), MetalError> {
        self.bytes(0, destination.len())?.read_into(destination)
    }

    #[cfg(test)]
    fn copy_u32_all(&self) -> Result<Vec<u32>, MetalError> {
        if !self.byte_len().is_multiple_of(size_of::<u32>()) {
            return Err(MetalError::BufferByteSizeOverflow);
        }
        let entries = self.byte_len() / size_of::<u32>();
        let mut values = vec![0_u32; entries];
        self.typed::<u32>(0, entries)?.read_all(&mut values)?;
        Ok(values)
    }
}

fn buffer_size_error<E>(_error: E) -> MetalError {
    MetalError::BufferByteSizeOverflow
}

fn cell_count_error<E>(_error: E) -> MetalError {
    MetalError::CellCountOutOfRange
}

fn bucket_count_error<E>(_error: E) -> MetalError {
    MetalError::BucketCountOutOfRange
}

fn parameter_range_error<E>(_error: E) -> MetalError {
    MetalError::ParametersOutOfRange
}

#[cfg(test)]
fn count_readback_error<E>(_error: E) -> MetalError {
    MetalError::CountReadbackFailed
}

#[cfg(test)]
fn count_staging_error<E>(_error: E) -> MetalError {
    MetalError::CountStagingAllocationFailed
}

pub(crate) struct MetalBuffersConfiguration<'a> {
    pub(crate) cells: u32,
    pub(crate) bucket_count: u32,
    pub(crate) event_capacity: usize,
    pub(crate) x_cells: &'a [u32],
    pub(crate) y_offsets: &'a [u32],
    pub(crate) memory_limit_bytes: usize,
}

pub(crate) struct MetalBuffers {
    context: Arc<MetalContext>,
    queue: CommandQueue,
    positive: MetalBuffer,
    negative: MetalBuffer,
    events: MetalBuffer,
    x_cells: MetalBuffer,
    y_offsets: MetalBuffer,
    pixels: MetalBuffer,
    cells: u32,
    bucket_count: u32,
    event_capacity: usize,
    histogram_bytes: usize,
    allocated_bytes: usize,
}

impl MetalBuffers {
    pub(crate) fn try_new(
        context: Arc<MetalContext>,
        configuration: MetalBuffersConfiguration<'_>,
    ) -> Result<Self, MetalError> {
        if configuration.cells == 0
            || configuration.bucket_count == 0
            || configuration.event_capacity == 0
        {
            return Err(MetalError::InvalidLayout);
        }
        let cell_count = usize::try_from(configuration.cells).map_err(cell_count_error)?;
        let bucket_count =
            usize::try_from(configuration.bucket_count).map_err(bucket_count_error)?;
        let histogram_entries = cell_count
            .checked_mul(bucket_count)
            .ok_or(MetalError::HistogramSizeOverflow)?;
        let histogram_bytes = histogram_entries
            .checked_mul(size_of::<u32>())
            .ok_or(MetalError::HistogramByteSizeOverflow)?;
        let event_bytes = configuration
            .event_capacity
            .checked_mul(size_of::<MetalEvent>())
            .ok_or(MetalError::EventBufferSizeOverflow)?;
        let x_bytes = configuration
            .x_cells
            .len()
            .checked_mul(size_of::<u32>())
            .ok_or(MetalError::ColumnMappingSizeOverflow)?;
        let y_bytes = configuration
            .y_offsets
            .len()
            .checked_mul(size_of::<u32>())
            .ok_or(MetalError::RowMappingSizeOverflow)?;
        let allocated_bytes = histogram_bytes
            .checked_mul(2)
            .and_then(|bytes| bytes.checked_add(event_bytes))
            .and_then(|bytes| bytes.checked_add(x_bytes))
            .and_then(|bytes| bytes.checked_add(y_bytes))
            .and_then(|bytes| bytes.checked_add(cell_count))
            .ok_or(MetalError::BufferByteSizeOverflow)?;
        if allocated_bytes > configuration.memory_limit_bytes {
            return Err(MetalError::MemoryLimitExceeded);
        }
        let device = &context.device;
        let positive = MetalBuffer::new_private(device, histogram_bytes)?;
        let negative = MetalBuffer::new_private(device, histogram_bytes)?;
        let events = MetalBuffer::new_shared(device, event_bytes)?;
        let x_cells = MetalBuffer::new_shared(device, x_bytes)?;
        let y_offsets = MetalBuffer::new_shared(device, y_bytes)?;
        let pixels = MetalBuffer::new_shared(device, cell_count)?;
        let buffers = [&positive, &negative, &events, &x_cells, &y_offsets, &pixels];
        let expected_lengths = [
            histogram_bytes,
            histogram_bytes,
            event_bytes,
            x_bytes,
            y_bytes,
            cell_count,
        ];
        if buffers
            .iter()
            .zip(expected_lengths)
            .any(|(buffer, expected)| buffer.byte_len() < expected)
        {
            return Err(MetalError::AllocationUndersized);
        }
        let allocated_bytes = buffers.iter().try_fold(0_usize, |total, buffer| {
            total
                .checked_add(buffer.byte_len())
                .ok_or(MetalError::BufferByteSizeOverflow)
        })?;
        if allocated_bytes > configuration.memory_limit_bytes {
            return Err(MetalError::MemoryLimitExceeded);
        }
        let queue = device.new_command_queue();
        let buffers = Self {
            context,
            queue,
            positive,
            negative,
            events,
            x_cells,
            y_offsets,
            pixels,
            cells: configuration.cells,
            bucket_count: configuration.bucket_count,
            event_capacity: configuration.event_capacity,
            histogram_bytes,
            allocated_bytes,
        };
        if !buffers.clear_counts() {
            return Err(MetalError::ClearFailed);
        }
        buffers.x_cells.write_u32_slice(configuration.x_cells)?;
        buffers.y_offsets.write_u32_slice(configuration.y_offsets)?;
        Ok(buffers)
    }

    pub(crate) fn write_event(&self, index: usize, event: MetalEvent) -> Result<(), MetalError> {
        if index >= self.event_capacity {
            return Err(MetalError::EventIndexOutOfRange);
        }
        self.events.write_event(index, event)
    }

    pub(crate) fn clear_counts(&self) -> bool {
        let Ok(range_length) = u64::try_from(self.histogram_bytes) else {
            return false;
        };
        let range = NSRange::new(0, range_length);
        autoreleasepool(|| {
            let command_buffer = self.queue.new_command_buffer();
            command_buffer.set_label("native preview histogram clear");
            let encoder = command_buffer.new_blit_command_encoder();
            encoder.fill_buffer(self.positive.raw(), range, 0);
            encoder.fill_buffer(self.negative.raw(), range, 0);
            encoder.end_encoding();
            command_buffer.commit();
            command_buffer.wait_until_completed();
            command_buffer.status() == MTLCommandBufferStatus::Completed
        })
    }

    fn validate_parameters(&self, parameters: &PreviewParameters) -> Result<(), MetalError> {
        if parameters.cells != self.cells || parameters.bucket_count != self.bucket_count {
            return Err(MetalError::ParametersOutOfRange);
        }
        let event_count = usize::try_from(parameters.event_count).map_err(parameter_range_error)?;
        if event_count > self.event_capacity || parameters.clear_count > self.bucket_count {
            return Err(MetalError::ParametersOutOfRange);
        }
        if parameters.clear_count > 0
            && parameters.clear_all == 0
            && parameters.clear_start_slot >= self.bucket_count
        {
            return Err(MetalError::ParametersOutOfRange);
        }
        if parameters.event_count > 0 && parameters.bucket_us == 0 {
            return Err(MetalError::ParametersOutOfRange);
        }
        Ok(())
    }

    pub(crate) fn accumulate(&self, parameters: &PreviewParameters) -> Result<(), MetalError> {
        self.validate_parameters(parameters)?;
        if parameters.clear_count == 0 && parameters.event_count == 0 {
            return Ok(());
        }
        let parameter_length =
            u64::try_from(size_of::<PreviewParameters>()).map_err(buffer_size_error)?;
        autoreleasepool(|| {
            let command_buffer = self.queue.new_command_buffer();
            command_buffer.set_label("native preview accumulation");
            if parameters.clear_count > 0 {
                let encoder = command_buffer.new_compute_command_encoder();
                encoder.set_compute_pipeline_state(&self.context.clear_pipeline);
                encoder.set_buffer(0, Some(self.positive.raw()), 0);
                encoder.set_buffer(1, Some(self.negative.raw()), 0);
                encoder.set_bytes(2, parameter_length, std::ptr::from_ref(parameters).cast());
                encoder.dispatch_threads(
                    MTLSize::new(u64::from(self.cells), 1, 1),
                    MTLSize::new(self.context.clear_threads, 1, 1),
                );
                encoder.end_encoding();
            }
            if parameters.event_count > 0 {
                let encoder = command_buffer.new_compute_command_encoder();
                encoder.set_compute_pipeline_state(&self.context.accumulate_pipeline);
                encoder.set_buffer(0, Some(self.events.raw()), 0);
                encoder.set_buffer(1, Some(self.positive.raw()), 0);
                encoder.set_buffer(2, Some(self.negative.raw()), 0);
                encoder.set_buffer(3, Some(self.x_cells.raw()), 0);
                encoder.set_buffer(4, Some(self.y_offsets.raw()), 0);
                encoder.set_bytes(5, parameter_length, std::ptr::from_ref(parameters).cast());
                encoder.dispatch_threads(
                    MTLSize::new(u64::from(parameters.event_count), 1, 1),
                    MTLSize::new(self.context.accumulate_threads, 1, 1),
                );
                encoder.end_encoding();
            }
            command_buffer.commit();
            command_buffer.wait_until_completed();
            if command_buffer.status() != MTLCommandBufferStatus::Completed {
                return Err(MetalError::AccumulationFailed {
                    status: format!("{:?}", command_buffer.status()),
                });
            }
            Ok(())
        })
    }

    pub(crate) fn render(
        &self,
        parameters: &PreviewParameters,
        pixels: &mut [u8],
    ) -> Result<(), MetalError> {
        self.validate_parameters(parameters)?;
        let cells = usize::try_from(self.cells).map_err(cell_count_error)?;
        if pixels.len() != cells {
            return Err(MetalError::FrameSizeMismatch);
        }
        let parameter_length =
            u64::try_from(size_of::<PreviewParameters>()).map_err(buffer_size_error)?;
        autoreleasepool(|| {
            let command_buffer = self.queue.new_command_buffer();
            command_buffer.set_label("native preview frame reduction");
            let encoder = command_buffer.new_compute_command_encoder();
            encoder.set_compute_pipeline_state(&self.context.reduce_pipeline);
            encoder.set_buffer(0, Some(self.positive.raw()), 0);
            encoder.set_buffer(1, Some(self.negative.raw()), 0);
            encoder.set_buffer(2, Some(self.pixels.raw()), 0);
            encoder.set_bytes(3, parameter_length, std::ptr::from_ref(parameters).cast());
            encoder.dispatch_threads(
                MTLSize::new(u64::from(self.cells), 1, 1),
                MTLSize::new(self.context.reduce_threads, 1, 1),
            );
            encoder.end_encoding();
            command_buffer.commit();
            command_buffer.wait_until_completed();
            if command_buffer.status() != MTLCommandBufferStatus::Completed {
                return Err(MetalError::FrameReductionFailed {
                    status: format!("{:?}", command_buffer.status()),
                });
            }
            Ok(())
        })?;
        self.pixels.copy_bytes_to(pixels)
    }

    pub(crate) fn cells(&self) -> u32 {
        self.cells
    }

    pub(crate) fn event_capacity(&self) -> usize {
        self.event_capacity
    }

    pub(crate) fn allocated_bytes(&self) -> usize {
        self.allocated_bytes
    }

    #[cfg(test)]
    pub(crate) fn read_counts(&self) -> Result<(Vec<u32>, Vec<u32>), MetalError> {
        let histogram_length = u64::try_from(self.histogram_bytes).map_err(count_readback_error)?;
        let positive = MetalBuffer::new_shared(&self.context.device, self.histogram_bytes)
            .map_err(count_staging_error)?;
        let negative = MetalBuffer::new_shared(&self.context.device, self.histogram_bytes)
            .map_err(count_staging_error)?;
        autoreleasepool(|| {
            let command_buffer = self.queue.new_command_buffer();
            command_buffer.set_label("native preview count readback");
            let encoder = command_buffer.new_blit_command_encoder();
            encoder.copy_from_buffer(self.positive.raw(), 0, positive.raw(), 0, histogram_length);
            encoder.copy_from_buffer(self.negative.raw(), 0, negative.raw(), 0, histogram_length);
            encoder.end_encoding();
            command_buffer.commit();
            command_buffer.wait_until_completed();
            if command_buffer.status() != MTLCommandBufferStatus::Completed {
                return Err(MetalError::CountReadbackFailed);
            }
            Ok(())
        })?;
        Ok((positive.copy_u32_all()?, negative.copy_u32_all()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metal_buffer_copies_typed_slices_with_checked_bounds_and_alignment() {
        let device = Device::system_default().expect("Metal device for buffer test");
        let buffer = MetalBuffer::new_shared(&device, 64).expect("shared Metal buffer");
        let values = [11_u32, 22, 33, 44];
        buffer.write_u32_slice(&values).unwrap();
        let all = buffer.copy_u32_all().unwrap();
        assert_eq!(&all[..values.len()], values.as_slice());
        assert!(all[values.len()..].iter().all(|value| *value == 0));

        let view = buffer.bytes(0, 64).unwrap();
        assert_eq!(view.len(), 64);
        let typed = view.typed::<u32>(0, 4).unwrap();
        let mut read = [0_u32; 4];
        typed.read_all(&mut read).unwrap();
        assert_eq!(read, values);

        let mut bytes = vec![0_u8; 16];
        buffer.copy_bytes_to(&mut bytes).unwrap();
        let expected = values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect::<Vec<_>>();
        assert_eq!(bytes, expected);

        let event = MetalEvent {
            t_us: 123,
            x: 4,
            y: 5,
            on: 1,
        };
        buffer.write_event(1, event).unwrap();
        let event_view = buffer.typed::<MetalEvent>(16, 1).unwrap();
        let mut events = [MetalEvent::default()];
        event_view.read_all(&mut events).unwrap();
        assert_eq!(events[0].t_us, 123);
        assert_eq!(events[0].x, 4);
        assert_eq!(events[0].y, 5);
        assert_eq!(events[0].on, 1);
    }

    #[test]
    fn metal_buffer_rejects_misaligned_undersized_and_overflowing_views() {
        let device = Device::system_default().expect("Metal device for buffer test");
        let buffer = MetalBuffer::new_shared(&device, 64).expect("shared Metal buffer");
        assert_eq!(
            buffer.bytes(usize::MAX, 1).err(),
            Some(MetalError::BufferByteSizeOverflow)
        );
        assert_eq!(
            buffer.bytes(60, 8).err(),
            Some(MetalError::AllocationUndersized)
        );
        assert_eq!(
            buffer.typed::<u32>(1, 1).err(),
            Some(MetalError::BufferAlignmentInvalid)
        );
        assert_eq!(
            buffer.typed::<MetalEvent>(3, 1).err(),
            Some(MetalError::BufferAlignmentInvalid)
        );
        assert_eq!(
            buffer.typed::<u32>(0, 17).err(),
            Some(MetalError::AllocationUndersized)
        );
        assert_eq!(
            buffer.typed::<u32>(0, usize::MAX).err(),
            Some(MetalError::BufferByteSizeOverflow)
        );
        assert_eq!(
            buffer.typed::<u32>(usize::MAX, 1).err(),
            Some(MetalError::BufferByteSizeOverflow)
        );
        assert_eq!(
            buffer.write_u32_slice(&[0_u32; 17]).unwrap_err(),
            MetalError::AllocationUndersized
        );
        let limited = buffer.typed::<u32>(0, 4).unwrap();
        assert_eq!(
            limited.write_all(&[1, 2, 3, 4, 5]).unwrap_err(),
            MetalError::AllocationUndersized
        );
        let mut oversized = [0_u32; 5];
        assert_eq!(
            limited.read_all(&mut oversized).unwrap_err(),
            MetalError::AllocationUndersized
        );
        let private = MetalBuffer::new_private(&device, 64).unwrap();
        assert_eq!(
            private.bytes(0, 4).err(),
            Some(MetalError::BufferNotCpuAccessible)
        );
        assert_eq!(
            private.write_u32_slice(&[1]).unwrap_err(),
            MetalError::BufferNotCpuAccessible
        );
    }
}
