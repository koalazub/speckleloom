use std::mem::size_of;

use native_stream_types::{MAX_NATIVE_BATCH_EVENTS, NativeEvent};

use crate::error::MetalError;
use crate::metal_ffi::{
    self, MetalBuffers, MetalBuffersConfiguration, MetalEvent, PreviewParameters,
};
use crate::model::{AccumulationWindow, BucketAdvance};

#[cfg(test)]
pub(crate) fn available() -> bool {
    metal_ffi::available()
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

pub(crate) struct MetalAccumulatorConfiguration<'a> {
    pub(crate) sensor_width: u32,
    pub(crate) sensor_height: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) bucket_count: usize,
    pub(crate) x_cells: &'a [u32],
    pub(crate) y_offsets: &'a [u32],
    pub(crate) memory_limit_bytes: usize,
}

pub(crate) struct MetalAccumulator {
    buffers: MetalBuffers,
    cells: u32,
    bucket_count: u32,
    event_capacity: usize,
    bucket_us: u64,
    window_start_us: u64,
    event_count: usize,
    event_overflow: bool,
}

impl MetalAccumulator {
    pub(crate) fn new(
        configuration: MetalAccumulatorConfiguration<'_>,
    ) -> Result<Self, MetalError> {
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
            return Err(MetalError::MappingLengthMismatch);
        }
        let cells = (width as usize)
            .checked_mul(height as usize)
            .ok_or(MetalError::CellCountOverflow)?;
        let cells_u32 = u32::try_from(cells).map_err(|_| MetalError::CellCountOutOfRange)?;
        let bucket_count_u32 =
            u32::try_from(bucket_count).map_err(|_| MetalError::BucketCountOutOfRange)?;
        let context = metal_ffi::context()?;
        let buffers = MetalBuffers::try_new(
            context,
            MetalBuffersConfiguration {
                cells: cells_u32,
                bucket_count: bucket_count_u32,
                event_capacity: MAX_NATIVE_BATCH_EVENTS,
                x_cells,
                y_offsets,
                memory_limit_bytes,
            },
        )?;
        let event_capacity = buffers.event_capacity();
        Ok(Self {
            buffers,
            cells: cells_u32,
            bucket_count: bucket_count_u32,
            event_capacity,
            bucket_us: 1,
            window_start_us: 0,
            event_count: 0,
            event_overflow: false,
        })
    }

    pub(crate) fn begin(&mut self, window: AccumulationWindow) {
        self.bucket_us = window.bucket_us;
        self.window_start_us = window.window_start_us;
        self.event_count = 0;
        self.event_overflow = false;
    }

    pub(crate) fn push_event(&mut self, event: NativeEvent) -> Result<(), MetalError> {
        if event.t_us < self.window_start_us {
            return Ok(());
        }
        if self.event_count >= self.event_capacity {
            self.event_overflow = true;
            return Ok(());
        }
        let packed = MetalEvent {
            t_us: event.t_us,
            x: event.x,
            y: event.y,
            on: u32::from(event.on),
        };
        self.buffers.write_event(self.event_count, packed)?;
        self.event_count += 1;
        Ok(())
    }

    pub(crate) fn finish(&mut self, advance: BucketAdvance) -> Result<(), MetalError> {
        if self.event_overflow {
            return Err(MetalError::EventBatchTooLarge);
        }
        if advance.clear_count == 0 && self.event_count == 0 {
            return Ok(());
        }
        let clear_count =
            u32::try_from(advance.clear_count).map_err(|_| MetalError::ParametersOutOfRange)?;
        let clear_start_slot = u32::try_from(advance.clear_start_slot)
            .map_err(|_| MetalError::ParametersOutOfRange)?;
        let event_count =
            u32::try_from(self.event_count).map_err(|_| MetalError::EventBufferSizeOverflow)?;
        let parameters = PreviewParameters {
            cells: self.cells,
            bucket_count: self.bucket_count,
            event_count,
            clear_count,
            clear_all: u32::from(advance.clear_all),
            clear_start_slot,
            reserved0: 0,
            reserved1: 0,
            bucket_us: self.bucket_us,
            window_start_us: self.window_start_us,
        };
        self.buffers.accumulate(&parameters)
    }

    pub(crate) fn render(&self, pixels: &mut [u8]) -> Result<(), MetalError> {
        if pixels.len() != self.buffers.cells() as usize {
            return Err(MetalError::FrameSizeMismatch);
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
        self.buffers.render(&parameters, pixels)
    }

    pub(crate) fn clear_counts(&self) -> bool {
        self.buffers.clear_counts()
    }

    pub(crate) fn allocated_bytes(&self) -> usize {
        self.buffers.allocated_bytes()
    }

    #[cfg(test)]
    pub(crate) fn read_counts(&self) -> Result<(Vec<u32>, Vec<u32>), MetalError> {
        self.buffers.read_counts()
    }
}
