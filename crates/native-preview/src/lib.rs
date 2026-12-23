use std::mem::size_of;

use native_stream_types::{NativeBatch, SensorGeometry};

mod backend;
mod cpu_accumulator;
mod error;
mod frame_buffer;
mod metal_accumulator;
mod metal_ffi;
mod model;
mod palette;
mod slot;

pub use backend::{AccumulatorFallbackReason, PreviewAccumulatorState};
pub use error::{MetalError, PreviewAllocation, PreviewError};
pub use frame_buffer::PreviewFrameBuffer;
pub use native_stream_types::NativePreviewFrame;
pub use palette::{
    PREVIEW_BACKGROUND_RGBA, PREVIEW_NEGATIVE_RGBA, PREVIEW_PALETTE, PREVIEW_POSITIVE_RGBA,
    preview_palette_rgba,
};
pub use slot::{LatestSlot, LatestSlotCounters, RetainedBytes};

use backend::PreviewBackend;
use frame_buffer::PreviewFrameMetadata;
use model::PreviewModel;

#[cfg(test)]
use metal_accumulator::MetalAccumulator;

pub const MAX_ACCUMULATION_MS: u32 = 10_000;
pub const MAX_PREVIEW_MEMORY_BYTES: usize = 192 * 1024 * 1024;
pub(crate) const WIRE_PREVIEW_MAX_EDGE: u32 = 640;
pub(crate) const PREVIEW_TIME_BUCKETS: usize = 10;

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
    pub last_batch_age: Option<std::time::Duration>,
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
    pub(crate) const fn wire(accumulator: PreviewAccumulator) -> Self {
        Self {
            resolution: PreviewResolution::LongestEdge(WIRE_PREVIEW_MAX_EDGE),
            accumulator,
            memory_limit_bytes: MAX_PREVIEW_MEMORY_BYTES,
        }
    }

    pub(crate) const fn full_resolution(accumulator: PreviewAccumulator) -> Self {
        Self {
            resolution: PreviewResolution::Sensor,
            accumulator,
            memory_limit_bytes: MAX_PREVIEW_MEMORY_BYTES,
        }
    }
}

pub struct NativePreview {
    model: PreviewModel,
    backend: PreviewBackend,
}

impl NativePreview {
    pub fn new(
        sensor_width: u32,
        sensor_height: u32,
        accumulation_ms: u32,
    ) -> Result<Self, PreviewError> {
        Self::try_with_config(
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
    ) -> Result<Self, PreviewError> {
        Self::try_with_config(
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
    ) -> Result<Self, PreviewError> {
        Self::try_with_config(sensor_width, sensor_height, accumulation_ms, config)
    }

    fn try_with_config(
        sensor_width: u32,
        sensor_height: u32,
        accumulation_ms: u32,
        config: PreviewConfig,
    ) -> Result<Self, PreviewError> {
        let model = PreviewModel::try_new(
            sensor_width,
            sensor_height,
            accumulation_ms,
            config.resolution,
            config.memory_limit_bytes,
        )?;
        let backend = PreviewBackend::select(config.accumulator, &model)?;
        Ok(Self { model, backend })
    }

    pub fn accumulator(&self) -> PreviewAccumulator {
        self.backend.accumulator()
    }

    pub fn accumulator_state(&self) -> PreviewAccumulatorState {
        self.backend.state()
    }

    #[cfg(test)]
    pub(crate) fn gpu_retained_bytes(&self) -> usize {
        self.backend.gpu_retained_bytes()
    }

    pub fn update(&mut self, batch: &NativeBatch) -> Result<(), PreviewError> {
        let prepared = self.model.prepare_batch(batch)?;
        self.backend.update(&self.model, &prepared, batch)?;
        self.model.commit_batch(&prepared);
        Ok(())
    }

    pub fn frame(&mut self) -> Result<NativePreviewFrame, PreviewError> {
        let mut pixels = Vec::new();
        let (last_batch, sequence) = self.render_frame_pixels(&mut pixels)?;
        Ok(NativePreviewFrame {
            sequence,
            width: self.model.width(),
            height: self.model.height(),
            sensor_width: self.model.sensor_width(),
            sensor_height: self.model.sensor_height(),
            sensor_clock_us: last_batch.sensor_clock_us,
            received_at: last_batch.received_at,
            pixels,
        })
    }

    pub fn render_into<'a>(
        &mut self,
        buffer: &'a mut PreviewFrameBuffer,
    ) -> Result<&'a NativePreviewFrame, PreviewError> {
        let (last_batch, sequence) = self.render_frame_pixels(buffer.pixels_mut())?;
        buffer.commit(PreviewFrameMetadata {
            sequence,
            width: self.model.width(),
            height: self.model.height(),
            sensor_width: self.model.sensor_width(),
            sensor_height: self.model.sensor_height(),
            sensor_clock_us: last_batch.sensor_clock_us,
            received_at: last_batch.received_at,
        });
        Ok(buffer.frame())
    }

    fn render_frame_pixels(
        &mut self,
        pixels: &mut Vec<u8>,
    ) -> Result<(model::LastBatch, u64), PreviewError> {
        let (last_batch, sequence) = self.model.frame_context()?;
        let cells = self.model.geometry().cells()?;
        self.ensure_frame_memory(pixels.capacity().max(cells))?;
        prepare_frame_pixels(pixels, cells)?;
        self.ensure_frame_memory(pixels.capacity())?;
        self.backend.render(&self.model, pixels.as_mut_slice())?;
        let sensor = SensorGeometry::new(self.model.sensor_width(), self.model.sensor_height())
            .map_err(|source| {
                PreviewError::FrameContract(native_acquisition::PreviewFailure::FrameGeometry {
                    source,
                })
            })?;
        native_acquisition::validate_frame_contract(
            self.model.width(),
            self.model.height(),
            self.model.sensor_width(),
            self.model.sensor_height(),
            pixels.as_slice(),
            sensor,
        )
        .map_err(PreviewError::FrameContract)?;
        let pixel_bytes = pixels.len();
        self.model.commit_frame(sequence, pixel_bytes);
        Ok((last_batch, sequence))
    }

    fn ensure_frame_memory(&self, pixel_capacity: usize) -> Result<(), PreviewError> {
        let frame_bytes = size_of::<NativePreviewFrame>().saturating_add(pixel_capacity);
        if self
            .retained_bytes()
            .saturating_add(self.backend.gpu_retained_bytes())
            .saturating_add(frame_bytes)
            > self.model.memory_limit_bytes()
        {
            return Err(PreviewError::FrameMemoryExceeded);
        }
        Ok(())
    }

    pub fn reset(&mut self) -> Result<(), PreviewError> {
        self.backend.ensure_healthy()?;
        self.model.reset_state();
        self.backend.reset_counts(&self.model)
    }

    pub fn set_accumulation_ms(&mut self, accumulation_ms: u32) -> Result<(), PreviewError> {
        let change = self.model.accumulation_change(accumulation_ms)?;
        self.backend.ensure_healthy()?;
        let Some(bucket_us) = change else {
            return Ok(());
        };
        self.model.apply_accumulation(accumulation_ms, bucket_us);
        self.backend.reset_counts(&self.model)
    }

    #[cfg(test)]
    pub(crate) fn dimensions(&self) -> (u32, u32) {
        (self.model.width(), self.model.height())
    }

    pub fn retained_bytes(&self) -> usize {
        size_of::<Self>()
            .saturating_add(self.model.mapping_capacity_bytes())
            .saturating_add(self.backend.retained_bytes())
    }

    pub fn stats(&self) -> NativePreviewStats {
        let statistics = self.model.statistics();
        NativePreviewStats {
            batches_processed: statistics.batches_processed,
            events_processed: statistics.events_processed,
            frames_built: statistics.frames_built,
            frame_pixel_bytes_built: statistics.frame_pixel_bytes_built,
            retained_capacity_bytes: self.retained_bytes(),
            maximum_frame_bytes: self.model.maximum_frame_bytes(),
            accumulation_ms: self.model.accumulation_ms(),
            sensor_clock_us: self.model.sensor_clock_us(),
            last_batch_age: self.model.last_batch_age(),
        }
    }

    #[cfg(test)]
    pub(crate) fn cpu_counts(&self) -> Option<(&[u32], &[u32])> {
        self.backend.cpu_counts()
    }

    #[cfg(test)]
    pub(crate) fn cpu_counts_mut(&mut self) -> Option<(&mut [u32], &mut [u32])> {
        self.backend.cpu_counts_mut()
    }

    #[cfg(test)]
    pub(crate) fn metal_accumulator(&self) -> Option<&MetalAccumulator> {
        self.backend.metal_accumulator()
    }
}

fn prepare_frame_pixels(pixels: &mut Vec<u8>, cells: usize) -> Result<(), PreviewError> {
    if pixels.len() != cells {
        if pixels.len() < cells {
            pixels
                .try_reserve_exact(cells - pixels.len())
                .map_err(|error| PreviewError::AllocationFailed {
                    resource: PreviewAllocation::FramePixels,
                    detail: error.to_string(),
                })?;
        }
        pixels.resize(cells, 0);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
