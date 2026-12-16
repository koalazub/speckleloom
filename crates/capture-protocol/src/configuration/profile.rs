use std::fmt::{Display, Formatter};

use native_stream_types::{
    EVK4_PIXEL_MASK_PROFILE, EVK4_SENSOR_GEOMETRY, EVK4_X_MASK_PROFILE, EVK4_Y_MASK_PROFILE,
    PixelMaskProfile, SensorGeometry, SensorMaskProfile,
};

use super::model::DeviceSensorConfiguration;
use crate::wire;

pub const MIN_RATE_LIMITER_PERIOD_US: u16 = 1;
pub const MAX_RATE_LIMITER_PERIOD_US: u16 = 200;
pub const RATE_LIMITER_EVENT_COUNT_BITS: u32 = 22;
pub const MAX_RATE_LIMITER_EVENTS: u32 = (1_u32 << RATE_LIMITER_EVENT_COUNT_BITS) - 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SensorMaskField {
    X,
    Y,
    Pixel,
}

impl SensorMaskField {
    pub const ALL: [Self; 3] = [Self::X, Self::Y, Self::Pixel];

    pub const fn name(self) -> &'static str {
        match self {
            Self::X => "x_mask",
            Self::Y => "y_mask",
            Self::Pixel => "pixel_mask",
        }
    }

    pub fn words(self, configuration: &DeviceSensorConfiguration) -> &[u64] {
        match self {
            Self::X => &configuration.x_mask,
            Self::Y => &configuration.y_mask,
            Self::Pixel => &configuration.pixel_mask,
        }
    }

    pub fn words_mut(self, configuration: &mut DeviceSensorConfiguration) -> &mut Vec<u64> {
        match self {
            Self::X => &mut configuration.x_mask,
            Self::Y => &mut configuration.y_mask,
            Self::Pixel => &mut configuration.pixel_mask,
        }
    }
}

impl Display for SensorMaskField {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.name())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SensorConfigurationProfile {
    geometry: SensorGeometry,
    x_mask: SensorMaskProfile,
    y_mask: SensorMaskProfile,
    pixel_mask: PixelMaskProfile,
    min_rate_limiter_period_us: u16,
    max_rate_limiter_period_us: u16,
    max_rate_limiter_events: u32,
}

impl SensorConfigurationProfile {
    pub const fn new(
        geometry: SensorGeometry,
        x_mask: SensorMaskProfile,
        y_mask: SensorMaskProfile,
        pixel_mask: PixelMaskProfile,
        min_rate_limiter_period_us: u16,
        max_rate_limiter_period_us: u16,
        max_rate_limiter_events: u32,
    ) -> Self {
        Self {
            geometry,
            x_mask,
            y_mask,
            pixel_mask,
            min_rate_limiter_period_us,
            max_rate_limiter_period_us,
            max_rate_limiter_events,
        }
    }

    pub const fn geometry(self) -> SensorGeometry {
        self.geometry
    }

    pub const fn x_mask_profile(self) -> SensorMaskProfile {
        self.x_mask
    }

    pub const fn y_mask_profile(self) -> SensorMaskProfile {
        self.y_mask
    }

    pub const fn pixel_mask_profile(self) -> PixelMaskProfile {
        self.pixel_mask
    }

    pub const fn linear_mask_profile(self, field: SensorMaskField) -> Option<SensorMaskProfile> {
        match field {
            SensorMaskField::X => Some(self.x_mask),
            SensorMaskField::Y => Some(self.y_mask),
            SensorMaskField::Pixel => None,
        }
    }

    pub const fn mask_word_count(self, field: SensorMaskField) -> usize {
        match field {
            SensorMaskField::X => self.x_mask.word_count(),
            SensorMaskField::Y => self.y_mask.word_count(),
            SensorMaskField::Pixel => self.pixel_mask.word_count,
        }
    }

    pub const fn min_rate_limiter_period_us(self) -> u16 {
        self.min_rate_limiter_period_us
    }

    pub const fn max_rate_limiter_period_us(self) -> u16 {
        self.max_rate_limiter_period_us
    }

    pub const fn max_rate_limiter_events(self) -> u32 {
        self.max_rate_limiter_events
    }

    pub const fn reference_period_in_range(self, reference_period_us: u16) -> bool {
        reference_period_us >= self.min_rate_limiter_period_us
            && reference_period_us <= self.max_rate_limiter_period_us
    }

    pub const fn maximum_events_in_range(self, maximum_events_per_period: u32) -> bool {
        maximum_events_per_period <= self.max_rate_limiter_events
    }

    pub const fn supports_clock(self, clock: wire::ClockValue) -> bool {
        match clock {
            wire::ClockValue::Internal
            | wire::ClockValue::InternalWithOutputEnabled
            | wire::ClockValue::External => true,
        }
    }
}

pub const EVK4_SENSOR_CONFIGURATION_PROFILE: SensorConfigurationProfile =
    SensorConfigurationProfile::new(
        EVK4_SENSOR_GEOMETRY,
        EVK4_X_MASK_PROFILE,
        EVK4_Y_MASK_PROFILE,
        EVK4_PIXEL_MASK_PROFILE,
        MIN_RATE_LIMITER_PERIOD_US,
        MAX_RATE_LIMITER_PERIOD_US,
        MAX_RATE_LIMITER_EVENTS,
    );
