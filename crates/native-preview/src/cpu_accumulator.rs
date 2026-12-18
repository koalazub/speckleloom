use std::mem::size_of;

use native_stream_types::NativeEvent;

use crate::backend::AccumulatorFallbackReason;
use crate::error::{PreviewAllocation, PreviewError};
use crate::model::{
    AccumulationWindow, BucketAdvance, CpuHistogramLayout, PreviewGeometry, PreviewModel,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CpuOrigin {
    Requested,
    Fallback(AccumulatorFallbackReason),
}

pub(crate) struct CpuHistograms {
    origin: CpuOrigin,
    cells: usize,
    bucket_count: usize,
    positive: Vec<u32>,
    negative: Vec<u32>,
}

impl CpuHistograms {
    pub(crate) fn allocate_for_model(
        model: &PreviewModel,
        origin: CpuOrigin,
    ) -> Result<Self, PreviewError> {
        let layout = model.cpu_histogram_layout()?;
        if model
            .structural_retained_bytes()
            .saturating_add(layout.bytes)
            .saturating_add(model.maximum_frame_bytes())
            > model.memory_limit_bytes()
        {
            return Err(PreviewError::CpuFallbackMemoryExceeded);
        }
        Self::try_allocate(origin, layout)
    }

    fn try_allocate(origin: CpuOrigin, layout: CpuHistogramLayout) -> Result<Self, PreviewError> {
        let mut positive = Vec::new();
        positive
            .try_reserve_exact(layout.entries)
            .map_err(|error| PreviewError::AllocationFailed {
                resource: PreviewAllocation::OnHistogram,
                detail: error.to_string(),
            })?;
        positive.resize(layout.entries, 0);
        let mut negative = Vec::new();
        negative
            .try_reserve_exact(layout.entries)
            .map_err(|error| PreviewError::AllocationFailed {
                resource: PreviewAllocation::OffHistogram,
                detail: error.to_string(),
            })?;
        negative.resize(layout.entries, 0);
        Ok(Self {
            origin,
            cells: layout.cells,
            bucket_count: layout.bucket_count,
            positive,
            negative,
        })
    }

    pub(crate) fn origin(&self) -> CpuOrigin {
        self.origin
    }

    pub(crate) fn clear(&mut self) {
        self.positive.fill(0);
        self.negative.fill(0);
    }

    pub(crate) fn advance(&mut self, advance: BucketAdvance) {
        if advance.clear_count == 0 {
            return;
        }
        if advance.clear_all {
            self.clear();
            return;
        }
        for step in 0..advance.clear_count {
            let slot = (advance.clear_start_slot + step) % self.bucket_count;
            let start = slot * self.cells;
            let end = start + self.cells;
            if let Some(positive) = self.positive.get_mut(start..end) {
                positive.fill(0);
            }
            if let Some(negative) = self.negative.get_mut(start..end) {
                negative.fill(0);
            }
        }
    }

    pub(crate) fn accumulate(
        &mut self,
        geometry: &PreviewGeometry,
        window: &AccumulationWindow,
        events: &[NativeEvent],
    ) {
        for event in events
            .iter()
            .filter(|event| event.t_us >= window.window_start_us)
        {
            let bucket = event.t_us / window.bucket_us;
            let slot = (bucket % self.bucket_count as u64) as usize * self.cells;
            let index = slot + geometry.mapped_index(*event);
            let counts = if event.on {
                &mut self.positive
            } else {
                &mut self.negative
            };
            if let Some(count) = counts.get_mut(index) {
                *count = count.saturating_add(1);
            }
        }
    }

    pub(crate) fn render(&self, pixels: &mut [u8]) {
        let cells = self.cells;
        for (block, output) in pixels.chunks_mut(1024).enumerate() {
            let mut balances = [0_i64; 1024];
            let offset = block * 1024;
            for bucket in 0..self.bucket_count {
                let start = bucket * cells + offset;
                let end = start + output.len();
                let (Some(positive), Some(negative)) = (
                    self.positive.get(start..end),
                    self.negative.get(start..end),
                ) else {
                    continue;
                };
                for ((balance, positive), negative) in balances
                    .iter_mut()
                    .zip(positive)
                    .zip(negative)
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

    pub(crate) fn retained_bytes(&self) -> usize {
        self.positive
            .capacity()
            .saturating_mul(size_of::<u32>())
            .saturating_add(self.negative.capacity().saturating_mul(size_of::<u32>()))
    }

    #[cfg(test)]
    pub(crate) fn counts(&self) -> (&[u32], &[u32]) {
        (&self.positive, &self.negative)
    }

    #[cfg(test)]
    pub(crate) fn counts_mut(&mut self) -> (&mut [u32], &mut [u32]) {
        (&mut self.positive, &mut self.negative)
    }
}
