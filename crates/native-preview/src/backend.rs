use native_stream_types::NativeBatch;

use crate::PreviewAccumulator;
use crate::cpu_accumulator::{CpuHistograms, CpuOrigin};
use crate::error::{MetalError, PreviewError};
use crate::metal_accumulator::{self, MetalAccumulator, MetalAccumulatorConfiguration};
use crate::model::{PreparedBatch, PreviewModel};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccumulatorFallbackReason {
    MetalUnavailable,
    MemoryBudget,
    InitializationFailed,
    RuntimeFailure,
    LayoutOverflow,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewAccumulatorState {
    CpuRequested,
    MetalActive,
    CpuFallback(AccumulatorFallbackReason),
    Failed(PreviewError),
}

pub(crate) enum PreviewBackend {
    Cpu(CpuHistograms),
    Metal(MetalAccumulator),
    Failed(PreviewError),
}

impl PreviewBackend {
    pub(crate) fn select(
        requested: PreviewAccumulator,
        model: &PreviewModel,
    ) -> Result<Self, PreviewError> {
        match requested {
            PreviewAccumulator::Cpu => Ok(Self::Cpu(CpuHistograms::allocate_for_model(
                model,
                CpuOrigin::Requested,
            )?)),
            PreviewAccumulator::Metal => {
                let fallback_reason = match metal_accumulator::estimated_allocated_bytes(
                    model.sensor_width(),
                    model.sensor_height(),
                    model.width(),
                    model.height(),
                    model.bucket_count(),
                ) {
                    Some(metal_bytes) => {
                        let base = model.structural_retained_bytes();
                        if base
                            .saturating_add(metal_bytes)
                            .saturating_add(model.maximum_frame_bytes())
                            <= model.memory_limit_bytes()
                        {
                            match MetalAccumulator::new(MetalAccumulatorConfiguration {
                                sensor_width: model.sensor_width(),
                                sensor_height: model.sensor_height(),
                                width: model.width(),
                                height: model.height(),
                                bucket_count: model.bucket_count(),
                                x_cells: model.geometry().x_cells(),
                                y_offsets: model.geometry().y_offsets(),
                                memory_limit_bytes: model.memory_limit_bytes(),
                            }) {
                                Ok(metal) => {
                                    if base
                                        .saturating_add(metal.allocated_bytes())
                                        .saturating_add(model.maximum_frame_bytes())
                                        <= model.memory_limit_bytes()
                                    {
                                        return Ok(Self::Metal(metal));
                                    }
                                    AccumulatorFallbackReason::MemoryBudget
                                }
                                Err(MetalError::Unavailable { .. }) => {
                                    AccumulatorFallbackReason::MetalUnavailable
                                }
                                Err(MetalError::MemoryLimitExceeded) => {
                                    AccumulatorFallbackReason::MemoryBudget
                                }
                                Err(_) => AccumulatorFallbackReason::InitializationFailed,
                            }
                        } else {
                            AccumulatorFallbackReason::MemoryBudget
                        }
                    }
                    None => AccumulatorFallbackReason::LayoutOverflow,
                };
                Ok(Self::Cpu(CpuHistograms::allocate_for_model(
                    model,
                    CpuOrigin::Fallback(fallback_reason),
                )?))
            }
        }
    }

    pub(crate) fn accumulator(&self) -> PreviewAccumulator {
        match self {
            Self::Cpu(_) | Self::Failed(_) => PreviewAccumulator::Cpu,
            Self::Metal(_) => PreviewAccumulator::Metal,
        }
    }

    pub(crate) fn update(
        &mut self,
        model: &PreviewModel,
        prepared: &PreparedBatch,
        batch: &NativeBatch,
    ) -> Result<(), PreviewError> {
        match self {
            Self::Cpu(histograms) => {
                histograms.advance(prepared.advance);
                histograms.accumulate(model.geometry(), &prepared.window, &batch.events);
                Ok(())
            }
            Self::Metal(metal) => {
                let result = (|| -> Result<(), MetalError> {
                    metal.begin(prepared.window);
                    for event in &batch.events {
                        metal.push_event(*event)?;
                    }
                    metal.finish(prepared.advance)
                })();
                match result {
                    Ok(()) => Ok(()),
                    Err(error) => {
                        let error = PreviewError::from(error);
                        *self = Self::Failed(error.clone());
                        Err(error)
                    }
                }
            }
            Self::Failed(error) => Err(error.clone()),
        }
    }

    pub(crate) fn render(
        &self,
        model: &PreviewModel,
        pixels: &mut [u8],
    ) -> Result<(), PreviewError> {
        match self {
            Self::Cpu(histograms) => {
                if pixels.len() != model.geometry().cells()? {
                    return Err(PreviewError::DimensionOverflow);
                }
                histograms.render(pixels);
                Ok(())
            }
            Self::Metal(metal) => Ok(metal.render(pixels)?),
            Self::Failed(error) => Err(error.clone()),
        }
    }

    pub(crate) fn ensure_healthy(&self) -> Result<(), PreviewError> {
        match self {
            Self::Failed(error) => Err(error.clone()),
            Self::Cpu(_) | Self::Metal(_) => Ok(()),
        }
    }

    pub(crate) fn reset_counts(&mut self, model: &PreviewModel) -> Result<(), PreviewError> {
        match self {
            Self::Cpu(histograms) => {
                histograms.clear();
                return Ok(());
            }
            Self::Failed(error) => return Err(error.clone()),
            Self::Metal(metal) => {
                if metal.clear_counts() {
                    return Ok(());
                }
            }
        }
        *self = Self::Failed(PreviewError::Metal(MetalError::ClearFailed));
        match CpuHistograms::allocate_for_model(
            model,
            CpuOrigin::Fallback(AccumulatorFallbackReason::RuntimeFailure),
        ) {
            Ok(histograms) => {
                *self = Self::Cpu(histograms);
                Ok(())
            }
            Err(error) => {
                *self = Self::Failed(error.clone());
                Err(error)
            }
        }
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        match self {
            Self::Cpu(histograms) => histograms.retained_bytes(),
            Self::Metal(_) | Self::Failed(_) => 0,
        }
    }

    pub(crate) fn gpu_retained_bytes(&self) -> usize {
        match self {
            Self::Metal(metal) => metal.allocated_bytes(),
            Self::Cpu(_) | Self::Failed(_) => 0,
        }
    }

    pub(crate) fn state(&self) -> PreviewAccumulatorState {
        match self {
            Self::Cpu(histograms) => match histograms.origin() {
                CpuOrigin::Requested => PreviewAccumulatorState::CpuRequested,
                CpuOrigin::Fallback(reason) => PreviewAccumulatorState::CpuFallback(reason),
            },
            Self::Metal(_) => PreviewAccumulatorState::MetalActive,
            Self::Failed(error) => PreviewAccumulatorState::Failed(error.clone()),
        }
    }

    #[cfg(test)]
    pub(crate) fn cpu_counts(&self) -> Option<(&[u32], &[u32])> {
        match self {
            Self::Cpu(histograms) => Some(histograms.counts()),
            Self::Metal(_) | Self::Failed(_) => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn cpu_counts_mut(&mut self) -> Option<(&mut [u32], &mut [u32])> {
        match self {
            Self::Cpu(histograms) => Some(histograms.counts_mut()),
            Self::Metal(_) | Self::Failed(_) => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn metal_accumulator(&self) -> Option<&MetalAccumulator> {
        match self {
            Self::Metal(metal) => Some(metal),
            Self::Cpu(_) | Self::Failed(_) => None,
        }
    }
}
