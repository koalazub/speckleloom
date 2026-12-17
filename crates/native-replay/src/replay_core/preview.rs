use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PreviewRuntime {
    #[default]
    RunningEmpty,
    RunningClean,
    RunningDirty,
    PausedEmpty,
    PausedClean,
    PausedDirty,
}

impl PreviewRuntime {
    pub fn is_paused(&self) -> bool {
        matches!(
            self,
            Self::PausedEmpty | Self::PausedClean | Self::PausedDirty
        )
    }

    pub fn pause(&mut self) {
        *self = match self {
            Self::RunningEmpty | Self::PausedEmpty => Self::PausedEmpty,
            Self::RunningClean | Self::PausedClean => Self::PausedClean,
            Self::RunningDirty | Self::PausedDirty => Self::PausedDirty,
        };
    }

    pub fn resume(&mut self) {
        *self = match self {
            Self::RunningEmpty | Self::PausedEmpty => Self::RunningEmpty,
            Self::RunningClean | Self::PausedClean => Self::RunningClean,
            Self::RunningDirty | Self::PausedDirty => Self::RunningDirty,
        };
    }

    pub fn has_data(&self) -> bool {
        !matches!(self, Self::RunningEmpty | Self::PausedEmpty)
    }

    pub fn set_data(&mut self, ready: bool) {
        *self = match (ready, self.is_paused()) {
            (true, true) => Self::PausedClean,
            (true, false) => Self::RunningClean,
            (false, true) => Self::PausedEmpty,
            (false, false) => Self::RunningEmpty,
        };
    }

    pub fn is_dirty(&self) -> bool {
        matches!(self, Self::RunningDirty | Self::PausedDirty)
    }

    pub fn mark_dirty(&mut self) {
        if !self.has_data() {
            return;
        }
        *self = match self {
            Self::RunningEmpty | Self::RunningClean | Self::RunningDirty => Self::RunningDirty,
            Self::PausedEmpty | Self::PausedClean | Self::PausedDirty => Self::PausedDirty,
        };
    }

    pub fn clear_dirty(&mut self) {
        *self = match self {
            Self::RunningEmpty => Self::RunningEmpty,
            Self::RunningClean | Self::RunningDirty => Self::RunningClean,
            Self::PausedEmpty => Self::PausedEmpty,
            Self::PausedClean | Self::PausedDirty => Self::PausedClean,
        };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayPreviewStats {
    pub batches_processed: u64,
    pub events_processed: u64,
    pub frames_built: u64,
    pub frame_pixel_bytes_built: u64,
    pub retained_capacity_bytes: usize,
    pub maximum_frame_bytes: usize,
    pub accumulation_ms: u32,
    pub sensor_clock_us: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayFrame {
    pub sequence: u64,
    pub width: u32,
    pub height: u32,
    pub sensor_width: u32,
    pub sensor_height: u32,
    pub sensor_clock_us: u64,
    pub pixels: Vec<u8>,
    pub build_time: Duration,
}
