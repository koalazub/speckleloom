use std::mem::size_of;

use native_stream_types::{MAX_NATIVE_BATCH_EVENTS, NativeEvent};

use crate::error::MetalError;
use crate::metal_ffi::{
    self, MetalBuffers, MetalBuffersConfiguration, MetalEvent, PreviewParameters,
};
use crate::model::{AccumulationWindow, BucketAdvance};

pub(crate) fn estimated_allocated_bytes(
    sensor_width: u32,
    sensor_height: u32,
    width: u32,
    height: u32,
    bucket_count: usize,
) -> Option<usize> {
    let Ok(width) = usize::try_from(width) else {
        return None;
    };
    let Ok(height) = usize::try_from(height) else {
        return None;
    };
    let cells = width.checked_mul(height)?;
    let histogram_entries = cells.checked_mul(bucket_count)?;
    let histogram_bytes = histogram_entries.checked_mul(size_of::<u32>())?;
    let event_bytes = MAX_NATIVE_BATCH_EVENTS.checked_mul(size_of::<MetalEvent>())?;
    let Ok(sensor_width) = usize::try_from(sensor_width) else {
        return None;
    };
    let Ok(sensor_height) = usize::try_from(sensor_height) else {
        return None;
    };
    let x_bytes = sensor_width.checked_mul(size_of::<u32>())?;
    let y_bytes = sensor_height.checked_mul(size_of::<u32>())?;
    histogram_bytes
        .checked_mul(2)?
        .checked_add(event_bytes)?
        .checked_add(x_bytes)?
        .checked_add(y_bytes)?
        .checked_add(cells)
}

fn mapping_length_error<E>(_error: E) -> MetalError {
    MetalError::MappingLengthMismatch
}

fn cell_count_out_of_range_error<E>(_error: E) -> MetalError {
    MetalError::CellCountOutOfRange
}

fn bucket_count_out_of_range_error<E>(_error: E) -> MetalError {
    MetalError::BucketCountOutOfRange
}

fn parameters_out_of_range_error<E>(_error: E) -> MetalError {
    MetalError::ParametersOutOfRange
}

fn event_buffer_size_error<E>(_error: E) -> MetalError {
    MetalError::EventBufferSizeOverflow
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
        let sensor_width = usize::try_from(sensor_width).map_err(mapping_length_error)?;
        let sensor_height = usize::try_from(sensor_height).map_err(mapping_length_error)?;
        if x_cells.len() != sensor_width || y_offsets.len() != sensor_height {
            return Err(MetalError::MappingLengthMismatch);
        }
        let width = usize::try_from(width).map_err(cell_count_out_of_range_error)?;
        let height = usize::try_from(height).map_err(cell_count_out_of_range_error)?;
        let cells = width
            .checked_mul(height)
            .ok_or(MetalError::CellCountOverflow)?;
        let cells_u32 = u32::try_from(cells).map_err(cell_count_out_of_range_error)?;
        let bucket_count_u32 =
            u32::try_from(bucket_count).map_err(bucket_count_out_of_range_error)?;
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
            u32::try_from(advance.clear_count).map_err(parameters_out_of_range_error)?;
        let clear_start_slot = u32::try_from(advance.clear_start_slot)
            .map_err(parameters_out_of_range_error)?;
        let event_count = u32::try_from(self.event_count).map_err(event_buffer_size_error)?;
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
        let cells = usize::try_from(self.buffers.cells()).map_err(cell_count_out_of_range_error)?;
        if pixels.len() != cells {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AccumulationWindow, BucketAdvance};

    #[test]
    fn estimated_allocation_rejects_dimension_overflow() {
        assert_eq!(
            estimated_allocated_bytes(u32::MAX, u32::MAX, u32::MAX, u32::MAX, usize::MAX),
            None
        );
        assert!(
            estimated_allocated_bytes(1_280, 720, 1_280, 720, 10).is_some_and(|bytes| bytes > 0)
        );
    }

    #[test]
    fn accumulator_rejects_event_overflow_before_launching_and_recovers_on_begin() {
        let mut accumulator = MetalAccumulator::new(MetalAccumulatorConfiguration {
            sensor_width: 1,
            sensor_height: 1,
            width: 1,
            height: 1,
            bucket_count: 1,
            x_cells: &[0],
            y_offsets: &[0],
            memory_limit_bytes: 16 * 1024 * 1024,
        })
        .expect("Metal accumulator");
        accumulator.begin(AccumulationWindow {
            bucket_us: 1_000,
            bucket_count: 1,
            window_start_us: 0,
        });
        accumulator.event_count = accumulator.event_capacity;
        accumulator
            .push_event(NativeEvent {
                t_us: 1,
                x: 0,
                y: 0,
                on: true,
            })
            .unwrap();
        assert!(accumulator.event_overflow);
        assert_eq!(
            accumulator.finish(BucketAdvance {
                clear_count: 0,
                clear_all: false,
                clear_start_slot: 0,
            }),
            Err(MetalError::EventBatchTooLarge)
        );
        accumulator.begin(AccumulationWindow {
            bucket_us: 1_000,
            bucket_count: 1,
            window_start_us: 0,
        });
        assert!(
            accumulator
                .finish(BucketAdvance {
                    clear_count: 0,
                    clear_all: false,
                    clear_start_slot: 0,
                })
                .is_ok()
        );
    }
}
