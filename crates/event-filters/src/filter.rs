use std::{
    error::Error,
    fmt::{Display, Formatter},
};

use native_stream_types::SensorGeometry;

use crate::replay::{SENSOR_TIME_END_EXCLUSIVE_MAX, SensorTimeRange};

pub const MAX_FILTER_COUNT: usize = 5;
pub const MAX_STATE_SENSOR_PIXELS: u64 = 2_097_152;
pub const MAX_FILTER_STATE_BYTES: u64 = 48 * 1024 * 1024;
pub const MAX_NEIGHBOR_RADIUS: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FilterChainRequirements {
    pub has_refractory: bool,
    pub has_neighbor: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterKind {
    TemporalRange,
    SpatialRoi,
    Polarity,
    PerPixelRefractory,
    SpatiotemporalNeighbor,
}

impl FilterKind {
    pub(crate) const fn bit(self) -> u8 {
        match self {
            Self::TemporalRange => 1 << 0,
            Self::SpatialRoi => 1 << 1,
            Self::Polarity => 1 << 2,
            Self::PerPixelRefractory => 1 << 3,
            Self::SpatiotemporalNeighbor => 1 << 4,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterError {
    SensorGeometryOverflow,
    SensorGeometryOutOfBounds,
    FilterCountExceeded,
    DuplicateFilterKind(FilterKind),
    SensorStateLimitExceeded,
    FilterStateByteBudgetExceeded,
    InvalidTemporalRange,
    TemporalRangeOutsideReplay,
    InvalidSpatialRoi,
    SpatialRoiOutsideGeometry,
    ZeroRefractory,
    ZeroNeighborWindow,
    InvalidNeighborRadius,
    InvalidNeighborCount { maximum: u32 },
    EventCoordinateOutsideGeometry { x: u16, y: u16 },
    TemporalStateNotConfigured,
}

impl Display for FilterError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SensorGeometryOverflow => formatter.write_str("sensor geometry overflows"),
            Self::SensorGeometryOutOfBounds => {
                formatter.write_str("sensor geometry is outside the analysis bounds")
            }
            Self::FilterCountExceeded => {
                formatter.write_str("filter pipeline exceeds the supported filter count")
            }
            Self::DuplicateFilterKind(_) => {
                formatter.write_str("a filter type may appear only once in the pipeline")
            }
            Self::SensorStateLimitExceeded => {
                formatter.write_str("temporal filters exceed the bounded sensor-state size")
            }
            Self::FilterStateByteBudgetExceeded => {
                formatter.write_str("filter temporal state exceeds its byte budget")
            }
            Self::InvalidTemporalRange => {
                formatter.write_str("end_us_exclusive must be greater than start_us")
            }
            Self::TemporalRangeOutsideReplay => {
                formatter.write_str("temporal range must stay inside the replay bounds")
            }
            Self::InvalidSpatialRoi => {
                formatter.write_str("spatial ROI must have positive width and height")
            }
            Self::SpatialRoiOutsideGeometry => {
                formatter.write_str("spatial ROI exceeds sensor geometry")
            }
            Self::ZeroRefractory => formatter.write_str("refractory_us must be positive"),
            Self::ZeroNeighborWindow => formatter.write_str("time_window_us must be positive"),
            Self::InvalidNeighborRadius => write!(
                formatter,
                "radius_px must be between 1 and {MAX_NEIGHBOR_RADIUS}"
            ),
            Self::InvalidNeighborCount { maximum } => {
                write!(formatter, "min_neighbors must be between 1 and {maximum}")
            }
            Self::EventCoordinateOutsideGeometry { x, y } => {
                write!(
                    formatter,
                    "event coordinate ({x}, {y}) is outside sensor geometry"
                )
            }
            Self::TemporalStateNotConfigured => {
                formatter.write_str("temporal filter state is not configured")
            }
        }
    }
}

impl Error for FilterError {}

impl From<FilterError> for String {
    fn from(error: FilterError) -> Self {
        error.to_string()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterSpec {
    TemporalRange {
        start_us: u64,
        end_us_exclusive: u128,
    },
    SpatialRoi {
        x_min: u32,
        y_min: u32,
        x_max_exclusive: u32,
        y_max_exclusive: u32,
    },
    Polarity {
        include_on: bool,
        include_off: bool,
    },
    PerPixelRefractory {
        refractory_us: u64,
    },
    SpatiotemporalNeighbor {
        time_window_us: u64,
        radius_px: u8,
        min_neighbors: u16,
    },
}

impl FilterSpec {
    pub fn kind(&self) -> FilterKind {
        match self {
            Self::TemporalRange { .. } => FilterKind::TemporalRange,
            Self::SpatialRoi { .. } => FilterKind::SpatialRoi,
            Self::Polarity { .. } => FilterKind::Polarity,
            Self::PerPixelRefractory { .. } => FilterKind::PerPixelRefractory,
            Self::SpatiotemporalNeighbor { .. } => FilterKind::SpatiotemporalNeighbor,
        }
    }

    pub fn validate_encoding(&self) -> Result<(), FilterError> {
        match *self {
            Self::TemporalRange {
                start_us,
                end_us_exclusive,
            } => {
                if end_us_exclusive > SENSOR_TIME_END_EXCLUSIVE_MAX
                    || end_us_exclusive <= u128::from(start_us)
                {
                    return Err(FilterError::InvalidTemporalRange);
                }
            }
            Self::SpatialRoi {
                x_min,
                y_min,
                x_max_exclusive,
                y_max_exclusive,
            } => {
                if x_max_exclusive <= x_min || y_max_exclusive <= y_min {
                    return Err(FilterError::InvalidSpatialRoi);
                }
            }
            Self::Polarity { .. } => {}
            Self::PerPixelRefractory { refractory_us } => {
                if refractory_us == 0 {
                    return Err(FilterError::ZeroRefractory);
                }
            }
            Self::SpatiotemporalNeighbor {
                time_window_us,
                radius_px,
                min_neighbors,
            } => {
                if time_window_us == 0 {
                    return Err(FilterError::ZeroNeighborWindow);
                }
                if radius_px == 0 || radius_px > MAX_NEIGHBOR_RADIUS {
                    return Err(FilterError::InvalidNeighborRadius);
                }
                let limit = (2 * u32::from(radius_px) + 1).pow(2) - 1;
                if u32::from(min_neighbors) == 0 || u32::from(min_neighbors) > limit {
                    return Err(FilterError::InvalidNeighborCount { maximum: limit });
                }
            }
        }
        Ok(())
    }

    pub fn validate(&self, geometry: SensorGeometry) -> Result<(), FilterError> {
        self.validate_encoding()?;
        if let Self::SpatialRoi {
            x_max_exclusive,
            y_max_exclusive,
            ..
        } = *self
            && (x_max_exclusive > geometry.width() || y_max_exclusive > geometry.height())
        {
            return Err(FilterError::SpatialRoiOutsideGeometry);
        }
        Ok(())
    }
}

pub fn validate_filter_identity(filters: &[FilterSpec]) -> Result<(), FilterError> {
    if filters.len() > MAX_FILTER_COUNT {
        return Err(FilterError::FilterCountExceeded);
    }
    let mut kinds = 0_u8;
    for filter in filters {
        let kind = filter.kind();
        let bit = kind.bit();
        if kinds & bit != 0 {
            return Err(FilterError::DuplicateFilterKind(kind));
        }
        kinds |= bit;
    }
    Ok(())
}

pub fn validate_filter_chain(
    filters: &[FilterSpec],
    geometry: SensorGeometry,
    replay_bounds: Option<SensorTimeRange>,
) -> Result<FilterChainRequirements, FilterError> {
    validate_filter_identity(filters)?;
    let mut has_refractory = false;
    let mut has_neighbor = false;
    for filter in filters {
        filter.validate(geometry)?;
        match *filter {
            FilterSpec::TemporalRange {
                start_us,
                end_us_exclusive,
            } => {
                if let Some(bounds) = replay_bounds {
                    let Ok(range) = SensorTimeRange::new(start_us, end_us_exclusive) else {
                        return Err(FilterError::InvalidTemporalRange);
                    };
                    if !bounds.includes(range) {
                        return Err(FilterError::TemporalRangeOutsideReplay);
                    }
                }
            }
            FilterSpec::PerPixelRefractory { .. } => has_refractory = true,
            FilterSpec::SpatiotemporalNeighbor { .. } => has_neighbor = true,
            FilterSpec::SpatialRoi { .. } | FilterSpec::Polarity { .. } => {}
        }
    }
    if (has_refractory || has_neighbor) && geometry.pixel_count() > MAX_STATE_SENSOR_PIXELS {
        return Err(FilterError::SensorStateLimitExceeded);
    }
    let state_bytes = geometry.pixel_count()
        * (std::mem::size_of::<u64>() as u64 + std::mem::size_of::<bool>() as u64)
        * (u64::from(has_refractory) + 2 * u64::from(has_neighbor));
    if state_bytes > MAX_FILTER_STATE_BYTES {
        return Err(FilterError::FilterStateByteBudgetExceeded);
    }
    Ok(FilterChainRequirements {
        has_refractory,
        has_neighbor,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FilterStageCounts {
    pub kind: FilterKind,
    pub input_count: u64,
    pub retained_count: u64,
}

impl FilterStageCounts {
    pub fn rejected_count(self) -> u64 {
        self.input_count.saturating_sub(self.retained_count)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterCounts {
    pub input_count: u64,
    pub retained_count: u64,
    pub stages: Vec<FilterStageCounts>,
}

impl FilterCounts {
    pub fn rejected_count(&self) -> u64 {
        self.input_count.saturating_sub(self.retained_count)
    }
}
