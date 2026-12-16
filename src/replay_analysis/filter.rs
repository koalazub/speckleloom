use super::model::{
    MAX_FILTER_COUNT, MAX_FILTER_STATE_BYTES, MAX_NEIGHBOR_RADIUS, MAX_STATE_SENSOR_PIXELS,
    ReplayControllerError, SensorGeometry,
};
use super::timeline::{SensorTimeRange, format_duration_us};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemporalRangeFilter {
    pub start_us: u64,
    pub end_us_exclusive: u128,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpatialROIFilter {
    pub x_min: u32,
    pub y_min: u32,
    pub x_max_exclusive: u32,
    pub y_max_exclusive: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolarityFilter {
    pub include_on: bool,
    pub include_off: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PerPixelRefractoryFilter {
    pub refractory_us: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpatiotemporalNeighborFilter {
    pub time_window_us: u64,
    pub radius_px: u8,
    pub min_neighbors: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayFilterSpec {
    TemporalRange(TemporalRangeFilter),
    SpatialRoi(SpatialROIFilter),
    Polarity(PolarityFilter),
    PerPixelRefractory(PerPixelRefractoryFilter),
    SpatiotemporalNeighbor(SpatiotemporalNeighborFilter),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReplayFilterChain {
    pub filters: Vec<ReplayFilterSpec>,
}

impl ReplayFilterChain {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn validate(
        &self,
        sensor_time_range: SensorTimeRange,
        geometry: SensorGeometry,
    ) -> Result<(), ReplayControllerError> {
        geometry.validate()?;
        self.validate_identity()?;
        let mut has_temporal_state = false;
        for filter in &self.filters {
            match filter {
                ReplayFilterSpec::TemporalRange(filter) => {
                    let range = SensorTimeRange::new(filter.start_us, filter.end_us_exclusive)?;
                    if !sensor_time_range.includes(range) {
                        return Err(ReplayControllerError::InvalidRange(
                            "Choose a time range inside the replay.".into(),
                        ));
                    }
                }
                ReplayFilterSpec::SpatialRoi(filter) => {
                    if filter.x_min >= filter.x_max_exclusive
                        || filter.y_min >= filter.y_max_exclusive
                        || filter.x_max_exclusive > geometry.width
                        || filter.y_max_exclusive > geometry.height
                    {
                        return Err(ReplayControllerError::InvalidParameters(
                            "The selected area must have a positive size and stay inside the sensor frame.".into(),
                        ));
                    }
                }
                ReplayFilterSpec::Polarity(_) => {}
                ReplayFilterSpec::PerPixelRefractory(filter) => {
                    if filter.refractory_us == 0 {
                        return Err(ReplayControllerError::InvalidParameters(
                            "Per-pixel refractory duration must be at least 1 microsecond.".into(),
                        ));
                    }
                    has_temporal_state = true;
                }
                ReplayFilterSpec::SpatiotemporalNeighbor(filter) => {
                    if filter.time_window_us == 0
                        || !(1..=MAX_NEIGHBOR_RADIUS).contains(&filter.radius_px)
                    {
                        return Err(ReplayControllerError::InvalidParameters(format!(
                            "Neighbor time window must be positive and radius must be 1–{MAX_NEIGHBOR_RADIUS} pixels."
                        )));
                    }
                    let radius = u64::from(filter.radius_px);
                    let neighbor_limit = (2 * radius + 1).pow(2) - 1;
                    if filter.min_neighbors == 0 || u64::from(filter.min_neighbors) > neighbor_limit
                    {
                        return Err(ReplayControllerError::InvalidParameters(format!(
                            "Minimum neighbors must be 1–{neighbor_limit} for a {}-pixel radius.",
                            filter.radius_px
                        )));
                    }
                    has_temporal_state = true;
                }
            }
        }
        if has_temporal_state {
            if geometry.pixel_count() > MAX_STATE_SENSOR_PIXELS {
                return Err(ReplayControllerError::InvalidParameters(
                    "This sensor is too large for temporal filters.".into(),
                ));
            }
            let state_bytes = geometry.pixel_count()
                * self
                    .filters
                    .iter()
                    .map(|filter| match filter {
                        ReplayFilterSpec::PerPixelRefractory(_) => 9,
                        ReplayFilterSpec::SpatiotemporalNeighbor(_) => 18,
                        _ => 0,
                    })
                    .sum::<u64>();
            if state_bytes > MAX_FILTER_STATE_BYTES {
                return Err(ReplayControllerError::InvalidParameters(format!(
                    "Temporal filter state exceeds the {MAX_FILTER_STATE_BYTES}-byte published budget."
                )));
            }
        }
        Ok(())
    }

    pub(super) fn validate_identity(&self) -> Result<(), ReplayControllerError> {
        if self.filters.len() > MAX_FILTER_COUNT {
            return Err(ReplayControllerError::InvalidParameters(format!(
                "At most {MAX_FILTER_COUNT} distinct filters are supported."
            )));
        }
        let mut seen = [false; MAX_FILTER_COUNT];
        for filter in &self.filters {
            let kind = filter.kind();
            let index = kind.index();
            if seen[index] {
                return Err(ReplayControllerError::InvalidParameters(format!(
                    "{} may appear only once in the ordered filter chain.",
                    kind.label()
                )));
            }
            seen[index] = true;
        }
        Ok(())
    }

    pub fn kind_order(&self) -> Vec<ReplayFilterKind> {
        self.filters.iter().map(ReplayFilterSpec::kind).collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayFilterKind {
    TemporalRange,
    SpatialRoi,
    Polarity,
    PerPixelRefractory,
    SpatiotemporalNeighbor,
}

impl ReplayFilterKind {
    pub(super) fn index(self) -> usize {
        match self {
            Self::TemporalRange => 0,
            Self::SpatialRoi => 1,
            Self::Polarity => 2,
            Self::PerPixelRefractory => 3,
            Self::SpatiotemporalNeighbor => 4,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::TemporalRange => "Temporal range",
            Self::SpatialRoi => "Spatial ROI",
            Self::Polarity => "Polarity",
            Self::PerPixelRefractory => "Per-pixel refractory",
            Self::SpatiotemporalNeighbor => "Spatiotemporal neighbor",
        }
    }

    pub(super) fn add_element_id(self) -> &'static str {
        match self {
            Self::TemporalRange => "replay-filter-add-temporal-range",
            Self::SpatialRoi => "replay-filter-add-roi",
            Self::Polarity => "replay-filter-add-polarity",
            Self::PerPixelRefractory => "replay-filter-add-refractory",
            Self::SpatiotemporalNeighbor => "replay-filter-add-neighbor",
        }
    }
}

impl ReplayFilterSpec {
    pub fn kind(&self) -> ReplayFilterKind {
        match self {
            Self::TemporalRange(_) => ReplayFilterKind::TemporalRange,
            Self::SpatialRoi(_) => ReplayFilterKind::SpatialRoi,
            Self::Polarity(_) => ReplayFilterKind::Polarity,
            Self::PerPixelRefractory(_) => ReplayFilterKind::PerPixelRefractory,
            Self::SpatiotemporalNeighbor(_) => ReplayFilterKind::SpatiotemporalNeighbor,
        }
    }

    pub(super) fn summary(&self) -> String {
        match self {
            Self::TemporalRange(filter) => format!(
                "[{}, {})",
                format_duration_us(u128::from(filter.start_us)),
                format_duration_us(filter.end_us_exclusive)
            ),
            Self::SpatialRoi(filter) => format!(
                "X [{}, {}) · Y [{}, {}) px",
                filter.x_min, filter.x_max_exclusive, filter.y_min, filter.y_max_exclusive
            ),
            Self::Polarity(filter) => match (filter.include_on, filter.include_off) {
                (true, true) => "ON and OFF".into(),
                (true, false) => "ON only".into(),
                (false, true) => "OFF only".into(),
                (false, false) => "No polarity".into(),
            },
            Self::PerPixelRefractory(filter) => {
                format_duration_us(u128::from(filter.refractory_us))
            }
            Self::SpatiotemporalNeighbor(filter) => format!(
                "{} · radius {} px · at least {} neighbors",
                format_duration_us(u128::from(filter.time_window_us)),
                filter.radius_px,
                filter.min_neighbors
            ),
        }
    }
}

pub(super) fn filter_parameters(kind: ReplayFilterKind) -> &'static [FilterParameter] {
    match kind {
        ReplayFilterKind::TemporalRange => {
            &[FilterParameter::TemporalStart, FilterParameter::TemporalEnd]
        }
        ReplayFilterKind::SpatialRoi => &[
            FilterParameter::RoiXMin,
            FilterParameter::RoiYMin,
            FilterParameter::RoiXMaxExclusive,
            FilterParameter::RoiYMaxExclusive,
        ],
        ReplayFilterKind::Polarity => &[],
        ReplayFilterKind::PerPixelRefractory => &[FilterParameter::RefractoryUs],
        ReplayFilterKind::SpatiotemporalNeighbor => &[
            FilterParameter::NeighborWindowUs,
            FilterParameter::NeighborRadiusPx,
            FilterParameter::NeighborMinimum,
        ],
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayFilterStageCounts {
    pub filter: ReplayFilterKind,
    pub input_count: u64,
    pub retained_count: u64,
    pub rejected_count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayFilterCounts {
    pub input_count: u64,
    pub retained_count: u64,
    pub rejected_count: u64,
    pub stages: Vec<ReplayFilterStageCounts>,
}

impl ReplayFilterCounts {
    pub(super) fn validate(&self, chain: &ReplayFilterChain) -> Result<(), ReplayControllerError> {
        if self.input_count.checked_sub(self.retained_count) != Some(self.rejected_count)
            || self.stages.len() != chain.filters.len()
        {
            return Err(ReplayControllerError::InvalidSnapshot(
                "Filter rejection totals do not reconcile with retained counts or the active chain.".into(),
            ));
        }
        let mut expected_input = self.input_count;
        let mut stage_rejected = 0_u64;
        for (stage, filter) in self.stages.iter().zip(&chain.filters) {
            if stage.filter != filter.kind()
                || stage.input_count != expected_input
                || stage.input_count.checked_sub(stage.retained_count) != Some(stage.rejected_count)
            {
                return Err(ReplayControllerError::InvalidSnapshot(
                    "Per-filter input, retained, rejected, or order values do not reconcile."
                        .into(),
                ));
            }
            expected_input = stage.retained_count;
            stage_rejected = stage_rejected
                .checked_add(stage.rejected_count)
                .ok_or_else(|| {
                    ReplayControllerError::InvalidSnapshot(
                        "Per-filter rejection count overflowed.".into(),
                    )
                })?;
        }
        if expected_input != self.retained_count || stage_rejected != self.rejected_count {
            return Err(ReplayControllerError::InvalidSnapshot(
                "Per-filter rejection counts do not sum to the total result.".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterParameter {
    TemporalStart,
    TemporalEnd,
    RoiXMin,
    RoiYMin,
    RoiXMaxExclusive,
    RoiYMaxExclusive,
    RefractoryUs,
    NeighborWindowUs,
    NeighborRadiusPx,
    NeighborMinimum,
}

impl FilterParameter {
    pub(super) const COUNT: usize = 10;

    pub(super) fn index(self) -> usize {
        match self {
            Self::TemporalStart => 0,
            Self::TemporalEnd => 1,
            Self::RoiXMin => 2,
            Self::RoiYMin => 3,
            Self::RoiXMaxExclusive => 4,
            Self::RoiYMaxExclusive => 5,
            Self::RefractoryUs => 6,
            Self::NeighborWindowUs => 7,
            Self::NeighborRadiusPx => 8,
            Self::NeighborMinimum => 9,
        }
    }

    pub(super) fn key(self) -> &'static str {
        match self {
            Self::TemporalStart => "start-us",
            Self::TemporalEnd => "end-us-exclusive",
            Self::RoiXMin => "x-min",
            Self::RoiYMin => "y-min",
            Self::RoiXMaxExclusive => "x-max-exclusive",
            Self::RoiYMaxExclusive => "y-max-exclusive",
            Self::RefractoryUs => "refractory-us",
            Self::NeighborWindowUs => "time-window-us",
            Self::NeighborRadiusPx => "radius-px",
            Self::NeighborMinimum => "min-neighbors",
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::TemporalStart => "Start · sensor µs",
            Self::TemporalEnd => "End exclusive · sensor µs",
            Self::RoiXMin => "X minimum · px",
            Self::RoiYMin => "Y minimum · px",
            Self::RoiXMaxExclusive => "X maximum exclusive · px",
            Self::RoiYMaxExclusive => "Y maximum exclusive · px",
            Self::RefractoryUs => "Per-pixel refractory · µs",
            Self::NeighborWindowUs => "Neighbor time window · µs",
            Self::NeighborRadiusPx => "Neighbor radius · px (1–4)",
            Self::NeighborMinimum => "Minimum neighbors · count",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayFilterField {
    pub index: usize,
    pub parameter: FilterParameter,
}

impl ReplayFilterField {
    pub(super) fn value(self, chain: &ReplayFilterChain) -> Option<String> {
        let filter = chain.filters.get(self.index)?;
        Some(match (filter, self.parameter) {
            (ReplayFilterSpec::TemporalRange(filter), FilterParameter::TemporalStart) => {
                filter.start_us.to_string()
            }
            (ReplayFilterSpec::TemporalRange(filter), FilterParameter::TemporalEnd) => {
                filter.end_us_exclusive.to_string()
            }
            (ReplayFilterSpec::SpatialRoi(filter), FilterParameter::RoiXMin) => {
                filter.x_min.to_string()
            }
            (ReplayFilterSpec::SpatialRoi(filter), FilterParameter::RoiYMin) => {
                filter.y_min.to_string()
            }
            (ReplayFilterSpec::SpatialRoi(filter), FilterParameter::RoiXMaxExclusive) => {
                filter.x_max_exclusive.to_string()
            }
            (ReplayFilterSpec::SpatialRoi(filter), FilterParameter::RoiYMaxExclusive) => {
                filter.y_max_exclusive.to_string()
            }
            (ReplayFilterSpec::PerPixelRefractory(filter), FilterParameter::RefractoryUs) => {
                filter.refractory_us.to_string()
            }
            (
                ReplayFilterSpec::SpatiotemporalNeighbor(filter),
                FilterParameter::NeighborWindowUs,
            ) => filter.time_window_us.to_string(),
            (
                ReplayFilterSpec::SpatiotemporalNeighbor(filter),
                FilterParameter::NeighborRadiusPx,
            ) => filter.radius_px.to_string(),
            (
                ReplayFilterSpec::SpatiotemporalNeighbor(filter),
                FilterParameter::NeighborMinimum,
            ) => filter.min_neighbors.to_string(),
            _ => return None,
        })
    }

    pub(super) fn update(
        self,
        chain: &mut ReplayFilterChain,
        value: &str,
    ) -> Result<(), ReplayControllerError> {
        let filter = chain.filters.get_mut(self.index).ok_or_else(|| {
            ReplayControllerError::InvalidParameters(
                "The selected filter is no longer in the chain.".into(),
            )
        })?;
        let invalid = |expected: &str| {
            ReplayControllerError::InvalidParameters(format!(
                "{} must be {expected}.",
                self.parameter.label()
            ))
        };
        match (filter, self.parameter) {
            (ReplayFilterSpec::TemporalRange(filter), FilterParameter::TemporalStart) => {
                filter.start_us = value
                    .parse()
                    .map_err(|_| invalid("an unsigned 64-bit integer"))?;
            }
            (ReplayFilterSpec::TemporalRange(filter), FilterParameter::TemporalEnd) => {
                filter.end_us_exclusive = value
                    .parse()
                    .map_err(|_| invalid("an integer from 1 through 2^64"))?;
            }
            (ReplayFilterSpec::SpatialRoi(filter), FilterParameter::RoiXMin) => {
                filter.x_min = value
                    .parse()
                    .map_err(|_| invalid("an integer from 0 through 65536"))?;
            }
            (ReplayFilterSpec::SpatialRoi(filter), FilterParameter::RoiYMin) => {
                filter.y_min = value
                    .parse()
                    .map_err(|_| invalid("an integer from 0 through 65536"))?;
            }
            (ReplayFilterSpec::SpatialRoi(filter), FilterParameter::RoiXMaxExclusive) => {
                filter.x_max_exclusive = value
                    .parse()
                    .map_err(|_| invalid("an integer from 0 through 65536"))?;
            }
            (ReplayFilterSpec::SpatialRoi(filter), FilterParameter::RoiYMaxExclusive) => {
                filter.y_max_exclusive = value
                    .parse()
                    .map_err(|_| invalid("an integer from 0 through 65536"))?;
            }
            (ReplayFilterSpec::PerPixelRefractory(filter), FilterParameter::RefractoryUs) => {
                filter.refractory_us = value
                    .parse()
                    .map_err(|_| invalid("an unsigned 64-bit integer"))?;
            }
            (
                ReplayFilterSpec::SpatiotemporalNeighbor(filter),
                FilterParameter::NeighborWindowUs,
            ) => {
                filter.time_window_us = value
                    .parse()
                    .map_err(|_| invalid("an unsigned 64-bit integer"))?;
            }
            (
                ReplayFilterSpec::SpatiotemporalNeighbor(filter),
                FilterParameter::NeighborRadiusPx,
            ) => {
                filter.radius_px = value
                    .parse()
                    .map_err(|_| invalid("an integer from 1 through 4"))?;
            }
            (
                ReplayFilterSpec::SpatiotemporalNeighbor(filter),
                FilterParameter::NeighborMinimum,
            ) => {
                filter.min_neighbors = value
                    .parse()
                    .map_err(|_| invalid("an unsigned 16-bit integer"))?;
            }
            _ => {
                return Err(ReplayControllerError::InvalidParameters(
                    "The field does not belong to the selected filter.".into(),
                ));
            }
        }
        Ok(())
    }
}
