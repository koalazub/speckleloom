use std::mem::size_of;
use std::time::{Duration, Instant};

use native_stream_types::{
    MAX_NATIVE_BATCH_EVENTS, NativeBatch, NativeEvent, NativePreviewFrame, PreviewEdge,
    PreviewEdgeError, SensorGeometry, SensorGeometryError,
};

use crate::error::PreviewError;
use crate::{
    MAX_ACCUMULATION_MS, MAX_PREVIEW_MEMORY_BYTES, NativePreview, PREVIEW_TIME_BUCKETS,
    PreviewResolution,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LastBatch {
    pub(crate) sensor_clock_us: u64,
    pub(crate) received_at: Instant,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PreviewStatistics {
    pub(crate) batches_processed: u64,
    pub(crate) events_processed: u64,
    pub(crate) frames_built: u64,
    pub(crate) frame_pixel_bytes_built: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AccumulationWindow {
    pub(crate) bucket_us: u64,
    pub(crate) bucket_count: usize,
    pub(crate) window_start_us: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BucketAdvance {
    pub(crate) clear_count: usize,
    pub(crate) clear_all: bool,
    pub(crate) clear_start_slot: usize,
}

impl BucketAdvance {
    pub(crate) fn compute(
        last_bucket: Option<u64>,
        current_bucket: u64,
        bucket_count: usize,
    ) -> Self {
        let advance = last_bucket.map_or(0, |last| {
            current_bucket.saturating_sub(last).min(bucket_count as u64)
        }) as usize;
        let clear_all = advance == bucket_count;
        let clear_start_slot = match last_bucket {
            Some(last) if !clear_all && advance > 0 => {
                (last.saturating_add(1) % bucket_count as u64) as usize
            }
            _ => 0,
        };
        Self {
            clear_count: advance,
            clear_all,
            clear_start_slot,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CpuHistogramLayout {
    pub(crate) cells: usize,
    pub(crate) bucket_count: usize,
    pub(crate) entries: usize,
    pub(crate) bytes: usize,
}

fn preview_geometry_error(error: SensorGeometryError) -> PreviewError {
    match error {
        SensorGeometryError::ZeroDimension { .. } => PreviewError::SensorDimensionsNotPositive,
        SensorGeometryError::EdgeExceeded { .. } => PreviewError::SensorDimensionsOutOfRange,
        SensorGeometryError::PixelCountExceeded { .. } => PreviewError::SensorPixelLimitExceeded,
        SensorGeometryError::PixelCountOverflow { .. } => PreviewError::DimensionOverflow,
    }
}

fn preview_edge_error(error: PreviewEdgeError) -> PreviewError {
    match error {
        PreviewEdgeError::Zero => PreviewError::PreviewEdgeNotPositive,
        PreviewEdgeError::ExceedsMaximum { value, max_edge_px } => {
            PreviewError::PreviewEdgeOutOfRange {
                edge: value,
                max_edge_px,
            }
        }
    }
}

fn coordinate_mapping_error<E>(_conversion: E) -> PreviewError {
    PreviewError::CoordinateMappingOutOfRange
}

pub(crate) struct PreviewGeometry {
    sensor: SensorGeometry,
    frame: SensorGeometry,
    x_cells: Vec<u32>,
    y_offsets: Vec<u32>,
}

impl PreviewGeometry {
    fn try_new(
        sensor: SensorGeometry,
        resolution: PreviewResolution,
        bucket_count: usize,
        memory_limit_bytes: usize,
    ) -> Result<Self, PreviewError> {
        let requested = requested_dimensions(sensor, resolution)?;
        let (width, height) =
            fit_preview_dimensions(sensor, requested, bucket_count, memory_limit_bytes)?;
        let frame = SensorGeometry::new(width, height).map_err(preview_geometry_error)?;
        if !frame.fits_within(sensor) {
            return Err(PreviewError::SensorDimensionsOutOfRange);
        }
        let mut x_cells = Vec::new();
        x_cells
            .try_reserve_exact(sensor.width() as usize)
            .map_err(|error| PreviewError::AllocationFailed {
                resource: crate::error::PreviewAllocation::ColumnMapping,
                detail: error.to_string(),
            })?;
        for x in 0..sensor.width() {
            let mapped = (u64::from(x) * u64::from(width) / u64::from(sensor.width())) as usize;
            x_cells.push(u32::try_from(mapped).map_err(coordinate_mapping_error)?);
        }
        let mut y_offsets = Vec::new();
        y_offsets
            .try_reserve_exact(sensor.height() as usize)
            .map_err(|error| PreviewError::AllocationFailed {
                resource: crate::error::PreviewAllocation::RowMapping,
                detail: error.to_string(),
            })?;
        for y in 0..sensor.height() {
            let row = (u64::from(y) * u64::from(height) / u64::from(sensor.height())) as usize
                * width as usize;
            y_offsets.push(u32::try_from(row).map_err(coordinate_mapping_error)?);
        }
        Ok(Self {
            sensor,
            frame,
            x_cells,
            y_offsets,
        })
    }

    pub(crate) fn sensor_width(&self) -> u32 {
        self.sensor.width()
    }

    pub(crate) fn sensor_height(&self) -> u32 {
        self.sensor.height()
    }

    pub(crate) fn width(&self) -> u32 {
        self.frame.width()
    }

    pub(crate) fn height(&self) -> u32 {
        self.frame.height()
    }

    pub(crate) fn cells(&self) -> Result<usize, PreviewError> {
        self.frame
            .pixel_count_usize()
            .map_err(preview_geometry_error)
    }

    pub(crate) fn x_cells(&self) -> &[u32] {
        &self.x_cells
    }

    pub(crate) fn y_offsets(&self) -> &[u32] {
        &self.y_offsets
    }

    pub(crate) fn mapped_index(&self, event: NativeEvent) -> usize {
        let y = match self.y_offsets.get(usize::from(event.y)) {
            Some(offset) => *offset as usize,
            None => 0,
        };
        let x = match self.x_cells.get(usize::from(event.x)) {
            Some(cell) => *cell as usize,
            None => 0,
        };
        y.saturating_add(x)
    }

    pub(crate) fn mapping_retained_bytes(&self) -> usize {
        self.x_cells
            .capacity()
            .saturating_mul(size_of::<u32>())
            .saturating_add(self.y_offsets.capacity().saturating_mul(size_of::<u32>()))
    }
}

pub(crate) struct PreparedBatch {
    pub(crate) window: AccumulationWindow,
    pub(crate) advance: BucketAdvance,
    pub(crate) next_last_bucket: u64,
    pub(crate) last_event_t_us: Option<u64>,
    pub(crate) sensor_clock_us: u64,
    pub(crate) received_at: Instant,
    pub(crate) event_count: usize,
}

pub(crate) struct PreviewModel {
    geometry: PreviewGeometry,
    frame_cells: usize,
    accumulation_ms: u32,
    memory_limit_bytes: usize,
    bucket_us: u64,
    bucket_count: usize,
    last_bucket: Option<u64>,
    last_event_t_us: Option<u64>,
    last_batch: Option<LastBatch>,
    sequence: u64,
    statistics: PreviewStatistics,
}

impl PreviewModel {
    pub(crate) fn try_new(
        sensor_width: u32,
        sensor_height: u32,
        accumulation_ms: u32,
        resolution: PreviewResolution,
        memory_limit_bytes: usize,
    ) -> Result<Self, PreviewError> {
        validate_accumulation_ms(accumulation_ms)?;
        if memory_limit_bytes == 0 || memory_limit_bytes > MAX_PREVIEW_MEMORY_BYTES {
            return Err(PreviewError::MemoryLimitOutOfRange {
                limit_bytes: memory_limit_bytes,
            });
        }
        let sensor =
            SensorGeometry::new(sensor_width, sensor_height).map_err(preview_geometry_error)?;
        let (_, bucket_us, bucket_count) = accumulation_layout(accumulation_ms);
        let geometry =
            PreviewGeometry::try_new(sensor, resolution, bucket_count, memory_limit_bytes)?;
        let frame_cells = geometry.cells()?;
        Ok(Self {
            geometry,
            frame_cells,
            accumulation_ms,
            memory_limit_bytes,
            bucket_us,
            bucket_count,
            last_bucket: None,
            last_event_t_us: None,
            last_batch: None,
            sequence: 0,
            statistics: PreviewStatistics::default(),
        })
    }

    pub(crate) fn sensor_width(&self) -> u32 {
        self.geometry.sensor_width()
    }

    pub(crate) fn sensor_height(&self) -> u32 {
        self.geometry.sensor_height()
    }

    pub(crate) fn width(&self) -> u32 {
        self.geometry.width()
    }

    pub(crate) fn height(&self) -> u32 {
        self.geometry.height()
    }

    pub(crate) fn geometry(&self) -> &PreviewGeometry {
        &self.geometry
    }

    pub(crate) fn accumulation_ms(&self) -> u32 {
        self.accumulation_ms
    }

    pub(crate) fn memory_limit_bytes(&self) -> usize {
        self.memory_limit_bytes
    }

    pub(crate) fn bucket_count(&self) -> usize {
        self.bucket_count
    }

    pub(crate) fn statistics(&self) -> PreviewStatistics {
        self.statistics
    }

    pub(crate) fn sensor_clock_us(&self) -> Option<u64> {
        self.last_batch.map(|batch| batch.sensor_clock_us)
    }

    pub(crate) fn last_batch_age(&self) -> Option<Duration> {
        self.last_batch
            .map(|batch| Instant::now().saturating_duration_since(batch.received_at))
    }

    pub(crate) fn maximum_frame_bytes(&self) -> usize {
        self.frame_cells
            .saturating_add(size_of::<NativePreviewFrame>())
    }

    pub(crate) fn structural_retained_bytes(&self) -> usize {
        size_of::<NativePreview>().saturating_add(self.geometry.mapping_retained_bytes())
    }

    pub(crate) fn mapping_capacity_bytes(&self) -> usize {
        self.geometry.mapping_retained_bytes()
    }

    pub(crate) fn cpu_histogram_layout(&self) -> Result<CpuHistogramLayout, PreviewError> {
        let cells = self.geometry.cells()?;
        let entries = cells
            .checked_mul(self.bucket_count)
            .ok_or(PreviewError::HistogramSizeOverflow)?;
        let bytes = entries
            .checked_mul(size_of::<u32>())
            .and_then(|bytes| bytes.checked_mul(2))
            .ok_or(PreviewError::HistogramByteSizeOverflow)?;
        Ok(CpuHistogramLayout {
            cells,
            bucket_count: self.bucket_count,
            entries,
            bytes,
        })
    }

    pub(crate) fn prepare_batch(&self, batch: &NativeBatch) -> Result<PreparedBatch, PreviewError> {
        if batch.events.len() > MAX_NATIVE_BATCH_EVENTS {
            return Err(PreviewError::BatchTooLarge);
        }
        if let Some(previous_clock) = self.sensor_clock_us()
            && batch.sensor_clock_us < previous_clock
        {
            return Err(PreviewError::SensorClockRegressed);
        }
        let mut previous_event_t_us = self.last_event_t_us;
        for event in &batch.events {
            if !self.geometry.sensor.contains(event.x, event.y) {
                return Err(PreviewError::EventCoordinateOutOfRange);
            }
            if let Some(previous) = previous_event_t_us
                && event.t_us < previous
            {
                return Err(PreviewError::EventTimestampRegressed);
            }
            if event.t_us > batch.sensor_clock_us {
                return Err(PreviewError::EventTimestampExceedsBatchClock);
            }
            previous_event_t_us = Some(event.t_us);
        }
        let current_bucket = batch.sensor_clock_us / self.bucket_us;
        let oldest_bucket = current_bucket.saturating_sub(self.bucket_count as u64 - 1);
        let window_start_us = oldest_bucket.saturating_mul(self.bucket_us);
        let window = AccumulationWindow {
            bucket_us: self.bucket_us,
            bucket_count: self.bucket_count,
            window_start_us,
        };
        let advance = BucketAdvance::compute(self.last_bucket, current_bucket, self.bucket_count);
        let next_last_bucket = match self.last_bucket {
            Some(last) if last >= current_bucket => last,
            _ => current_bucket,
        };
        Ok(PreparedBatch {
            window,
            advance,
            next_last_bucket,
            last_event_t_us: previous_event_t_us,
            sensor_clock_us: batch.sensor_clock_us,
            received_at: batch.received_at,
            event_count: batch.events.len(),
        })
    }

    pub(crate) fn commit_batch(&mut self, prepared: &PreparedBatch) {
        self.last_bucket = Some(prepared.next_last_bucket);
        self.last_event_t_us = prepared.last_event_t_us;
        self.last_batch = Some(LastBatch {
            sensor_clock_us: prepared.sensor_clock_us,
            received_at: prepared.received_at,
        });
        self.statistics.batches_processed = self.statistics.batches_processed.saturating_add(1);
        self.statistics.events_processed = self
            .statistics
            .events_processed
            .saturating_add(prepared.event_count as u64);
    }

    pub(crate) fn frame_context(&self) -> Result<(LastBatch, u64), PreviewError> {
        let last_batch = self.last_batch.ok_or(PreviewError::NoBatch)?;
        let sequence = self
            .sequence
            .checked_add(1)
            .ok_or(PreviewError::FrameSequenceExhausted)?;
        Ok((last_batch, sequence))
    }

    pub(crate) fn commit_frame(&mut self, sequence: u64, pixel_bytes: usize) {
        self.sequence = sequence;
        self.statistics.frames_built = self.statistics.frames_built.saturating_add(1);
        self.statistics.frame_pixel_bytes_built = self
            .statistics
            .frame_pixel_bytes_built
            .saturating_add(pixel_bytes as u64);
    }

    pub(crate) fn reset_state(&mut self) {
        self.last_bucket = None;
        self.last_event_t_us = None;
        self.last_batch = None;
    }

    pub(crate) fn accumulation_change(
        &self,
        accumulation_ms: u32,
    ) -> Result<Option<u64>, PreviewError> {
        validate_accumulation_ms(accumulation_ms)?;
        if accumulation_ms == self.accumulation_ms {
            return Ok(None);
        }
        let (_, bucket_us, bucket_count) = accumulation_layout(accumulation_ms);
        if bucket_count != self.bucket_count {
            return Err(PreviewError::BucketCountChanged);
        }
        Ok(Some(bucket_us))
    }

    pub(crate) fn apply_accumulation(&mut self, accumulation_ms: u32, bucket_us: u64) {
        self.accumulation_ms = accumulation_ms;
        self.bucket_us = bucket_us;
        self.last_bucket = None;
    }
}

pub(crate) fn validate_accumulation_ms(accumulation_ms: u32) -> Result<(), PreviewError> {
    if !(1..=MAX_ACCUMULATION_MS).contains(&accumulation_ms) {
        return Err(PreviewError::AccumulationOutOfRange { accumulation_ms });
    }
    Ok(())
}

pub(crate) fn accumulation_layout(accumulation_ms: u32) -> (u64, u64, usize) {
    let window_us = u64::from(accumulation_ms) * 1_000;
    let bucket_us = (window_us / PREVIEW_TIME_BUCKETS as u64).max(1);
    let bucket_count = window_us.div_ceil(bucket_us) as usize;
    (window_us, bucket_us, bucket_count)
}

fn requested_dimensions(
    sensor: SensorGeometry,
    resolution: PreviewResolution,
) -> Result<(u32, u32), PreviewError> {
    match resolution {
        PreviewResolution::Sensor => Ok((sensor.width(), sensor.height())),
        PreviewResolution::LongestEdge(edge) => {
            let edge = PreviewEdge::new(edge).map_err(preview_edge_error)?;
            Ok(scale_to_edge(sensor, edge.get()))
        }
    }
}

fn scale_to_edge(sensor: SensorGeometry, edge: u32) -> (u32, u32) {
    let longest = u64::from(sensor.width().max(sensor.height()));
    if longest <= u64::from(edge) {
        return (sensor.width(), sensor.height());
    }
    let edge = u64::from(edge);
    let width = (u64::from(sensor.width()) * edge / longest).max(1) as u32;
    let height = (u64::from(sensor.height()) * edge / longest).max(1) as u32;
    (width, height)
}

fn preview_required_bytes(
    cells: usize,
    bucket_count: usize,
    sensor: SensorGeometry,
) -> Option<usize> {
    let histogram_entries = cells.checked_mul(bucket_count)?;
    let histogram_bytes = histogram_entries
        .checked_mul(size_of::<u32>())?
        .checked_mul(2)?;
    size_of::<NativePreview>()
        .checked_add(histogram_bytes)?
        .checked_add(
            (sensor.width() as usize)
                .checked_add(sensor.height() as usize)?
                .checked_mul(size_of::<u32>())?,
        )?
        .checked_add(cells)?
        .checked_add(size_of::<NativePreviewFrame>())
}

fn fit_preview_dimensions(
    sensor: SensorGeometry,
    requested: (u32, u32),
    bucket_count: usize,
    memory_limit_bytes: usize,
) -> Result<(u32, u32), PreviewError> {
    let fits = |width, height| -> Result<bool, PreviewError> {
        let cells = cell_count(width, height)?;
        Ok(preview_required_bytes(cells, bucket_count, sensor)
            .is_some_and(|bytes| bytes <= memory_limit_bytes))
    };
    if fits(requested.0, requested.1)? {
        return Ok(requested);
    }
    let mut low = 1_u32;
    let mut high = requested.0.max(requested.1);
    let mut best = None;
    while low <= high {
        let middle = low + (high - low) / 2;
        let candidate = scale_to_edge(sensor, middle);
        if fits(candidate.0, candidate.1)? {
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
    best.ok_or(PreviewError::PreviewMemoryFitExceeded)
}

pub(crate) fn cell_count(width: u32, height: u32) -> Result<usize, PreviewError> {
    SensorGeometry::new(width, height)
        .map_err(preview_geometry_error)?
        .pixel_count_usize()
        .map_err(preview_geometry_error)
}
