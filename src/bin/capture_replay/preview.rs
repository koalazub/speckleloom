#[cfg(any(test, feature = "test-support"))]
use native_preview::MetalError;
use native_preview::{
    MAX_PREVIEW_MEMORY_BYTES, NativePreview, NativePreviewFrame, NativePreviewStats,
    PreviewAccumulator, PreviewAccumulatorState, PreviewConfig, PreviewError, PreviewResolution,
};
use native_replay::NativeReplayInfo;
use native_stream_types::{MAX_NATIVE_PREVIEW_EDGE, NativeBatch};

#[cfg(any(test, feature = "test-support"))]
const PREVIEW_FAULT_ENVIRONMENT: &str = "CAPTURE_REPLAY_TEST_PREVIEW_FAULT";

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PreviewFault {
    Reset,
    Settings,
}

#[cfg(any(test, feature = "test-support"))]
impl PreviewFault {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "reset" => Some(Self::Reset),
            "settings" => Some(Self::Settings),
            _ => None,
        }
    }

    fn from_environment() -> Option<Self> {
        std::env::var(Self::ENVIRONMENT)
            .ok()
            .as_deref()
            .and_then(Self::parse)
    }

    const ENVIRONMENT: &'static str = PREVIEW_FAULT_ENVIRONMENT;
}

pub(super) struct ReplayPreview {
    native: NativePreview,
    #[cfg(any(test, feature = "test-support"))]
    fault: Option<PreviewFault>,
}

impl ReplayPreview {
    pub(super) fn new_with_config(
        sensor_width: u32,
        sensor_height: u32,
        accumulation_ms: u32,
        config: PreviewConfig,
    ) -> Result<Self, String> {
        let native =
            NativePreview::new_with_config(sensor_width, sensor_height, accumulation_ms, config)?;
        Ok(Self {
            native,
            #[cfg(any(test, feature = "test-support"))]
            fault: PreviewFault::from_environment(),
        })
    }

    #[cfg(test)]
    pub(super) fn with_fault(mut self, fault: PreviewFault) -> Self {
        self.fault = Some(fault);
        self
    }

    pub(super) fn update(&mut self, batch: &NativeBatch) -> Result<(), PreviewError> {
        self.native.update(batch)
    }

    pub(super) fn frame(&mut self) -> Result<NativePreviewFrame, PreviewError> {
        self.native.frame()
    }

    pub(super) fn stats(&self) -> NativePreviewStats {
        self.native.stats()
    }

    pub(super) fn retained_bytes(&self) -> usize {
        self.native.retained_bytes()
    }

    pub(super) fn validate_reset(&self) -> Result<(), PreviewError> {
        #[cfg(any(test, feature = "test-support"))]
        if self.fault == Some(PreviewFault::Reset) {
            return Err(PreviewError::Metal(MetalError::ClearFailed));
        }
        match self.native.accumulator_state() {
            PreviewAccumulatorState::Failed(error) => Err(error),
            PreviewAccumulatorState::CpuRequested
            | PreviewAccumulatorState::MetalActive
            | PreviewAccumulatorState::CpuFallback(_) => Ok(()),
        }
    }

    pub(super) fn reset(&mut self) -> Result<(), PreviewError> {
        self.validate_reset()?;
        self.native.reset()
    }

    pub(super) fn set_accumulation_ms(&mut self, accumulation_ms: u32) -> Result<(), PreviewError> {
        #[cfg(any(test, feature = "test-support"))]
        if self.fault == Some(PreviewFault::Settings) {
            return Err(PreviewError::AccumulationOutOfRange { accumulation_ms });
        }
        self.native.set_accumulation_ms(accumulation_ms)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PreviewRuntime {
    #[default]
    RunningEmpty,
    RunningClean,
    RunningDirty,
    PausedEmpty,
    PausedClean,
    PausedDirty,
}

impl PreviewRuntime {
    pub(super) fn is_paused(&self) -> bool {
        matches!(
            self,
            Self::PausedEmpty | Self::PausedClean | Self::PausedDirty
        )
    }

    pub(super) fn pause(&mut self) {
        *self = match self {
            Self::RunningEmpty | Self::PausedEmpty => Self::PausedEmpty,
            Self::RunningClean | Self::PausedClean => Self::PausedClean,
            Self::RunningDirty | Self::PausedDirty => Self::PausedDirty,
        };
    }

    pub(super) fn resume(&mut self) {
        *self = match self {
            Self::RunningEmpty | Self::PausedEmpty => Self::RunningEmpty,
            Self::RunningClean | Self::PausedClean => Self::RunningClean,
            Self::RunningDirty | Self::PausedDirty => Self::RunningDirty,
        };
    }

    pub(super) fn has_data(&self) -> bool {
        !matches!(self, Self::RunningEmpty | Self::PausedEmpty)
    }

    pub(super) fn set_data(&mut self, ready: bool) {
        *self = match (ready, self.is_paused()) {
            (true, true) => Self::PausedClean,
            (true, false) => Self::RunningClean,
            (false, true) => Self::PausedEmpty,
            (false, false) => Self::RunningEmpty,
        };
    }

    pub(super) fn is_dirty(&self) -> bool {
        matches!(self, Self::RunningDirty | Self::PausedDirty)
    }

    pub(super) fn mark_dirty(&mut self) {
        if !self.has_data() {
            return;
        }
        *self = match self {
            Self::RunningEmpty | Self::RunningClean | Self::RunningDirty => Self::RunningDirty,
            Self::PausedEmpty | Self::PausedClean | Self::PausedDirty => Self::PausedDirty,
        };
    }

    pub(super) fn clear_dirty(&mut self) {
        *self = match self {
            Self::RunningEmpty => Self::RunningEmpty,
            Self::RunningClean | Self::RunningDirty => Self::RunningClean,
            Self::PausedEmpty => Self::PausedEmpty,
            Self::PausedClean | Self::PausedDirty => Self::PausedClean,
        };
    }
}

pub(super) fn new_preview(
    info: &NativeReplayInfo,
    accumulation_ms: u32,
) -> Result<ReplayPreview, String> {
    ReplayPreview::new_with_config(
        info.geometry.width(),
        info.geometry.height(),
        accumulation_ms,
        PreviewConfig {
            resolution: PreviewResolution::LongestEdge(MAX_NATIVE_PREVIEW_EDGE),
            accumulator: PreviewAccumulator::Cpu,
            memory_limit_bytes: MAX_PREVIEW_MEMORY_BYTES,
        },
    )
}
