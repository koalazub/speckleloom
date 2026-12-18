use native_stream_types::{NativeEvent, SensorGeometry, SensorGeometryError};

use crate::filter::{
    FilterCounts, FilterError, FilterSpec, FilterStageCounts, validate_filter_chain,
};
use crate::state::TemporalFilterState;

fn filter_geometry_error(error: SensorGeometryError) -> FilterError {
    match error {
        SensorGeometryError::ZeroDimension { .. }
        | SensorGeometryError::EdgeExceeded { .. }
        | SensorGeometryError::PixelCountExceeded { .. } => FilterError::SensorGeometryOutOfBounds,
        SensorGeometryError::PixelCountOverflow { .. } => FilterError::SensorGeometryOverflow,
    }
}

pub struct EventFilterPipeline {
    geometry: SensorGeometry,
    filters: Vec<FilterSpec>,
    temporal: TemporalFilterState,
    last_input_us: Option<u64>,
    generation: Option<u64>,
}

impl EventFilterPipeline {
    pub fn new(width: u32, height: u32, filters: Vec<FilterSpec>) -> Result<Self, FilterError> {
        let geometry = SensorGeometry::new(width, height).map_err(filter_geometry_error)?;
        let (filters, temporal) = Self::prepare(geometry, filters)?;
        Ok(Self {
            geometry,
            filters,
            temporal,
            last_input_us: None,
            generation: None,
        })
    }

    pub fn try_new(width: u32, height: u32, filters: Vec<FilterSpec>) -> Result<Self, FilterError> {
        Self::new(width, height, filters)
    }

    pub fn filters(&self) -> &[FilterSpec] {
        &self.filters
    }

    pub fn configure(&mut self, filters: Vec<FilterSpec>) -> Result<(), FilterError> {
        let (prepared_filters, temporal) = Self::prepare(self.geometry, filters)?;
        self.filters = prepared_filters;
        self.temporal = temporal;
        self.reset();
        Ok(())
    }

    pub fn try_configure(&mut self, filters: Vec<FilterSpec>) -> Result<(), FilterError> {
        self.configure(filters)
    }

    fn prepare(
        geometry: SensorGeometry,
        filters: Vec<FilterSpec>,
    ) -> Result<(Vec<FilterSpec>, TemporalFilterState), FilterError> {
        let requirements = validate_filter_chain(&filters, geometry, None)?;
        let pixels = geometry
            .pixel_count_usize()
            .map_err(filter_geometry_error)?;
        let temporal = TemporalFilterState::new(
            requirements.has_refractory,
            requirements.has_neighbor,
            pixels,
        );
        Ok((filters, temporal))
    }

    pub fn reset(&mut self) {
        self.last_input_us = None;
        self.generation = None;
        self.temporal.reset();
    }

    pub fn apply(
        &mut self,
        events: &mut Vec<NativeEvent>,
        generation: u64,
        seek: bool,
    ) -> Result<FilterCounts, FilterError> {
        let first = events.first().map(|event| event.t_us);
        let last = events.last().map(|event| event.t_us);
        let moved_backwards = matches!(
            (first, self.last_input_us),
            (Some(first), Some(previous)) if first < previous
        );
        let generation_changed = self.generation.is_some_and(|current| current != generation);
        if seek || generation_changed || moved_backwards {
            self.reset();
        }
        self.generation = Some(generation);
        if let Some(invalid) = events
            .iter()
            .find(|event| !self.geometry.contains(event.x, event.y))
        {
            return Err(FilterError::EventCoordinateOutsideGeometry {
                x: invalid.x,
                y: invalid.y,
            });
        }
        let input_count = events.len() as u64;
        let mut stages = Vec::with_capacity(self.filters.len());
        for filter in &self.filters {
            let input = events.len() as u64;
            match *filter {
                FilterSpec::TemporalRange {
                    start_us,
                    end_us_exclusive,
                } => events.retain(|event| {
                    let timestamp = u128::from(event.t_us);
                    timestamp >= u128::from(start_us) && timestamp < end_us_exclusive
                }),
                FilterSpec::SpatialRoi {
                    x_min,
                    y_min,
                    x_max_exclusive,
                    y_max_exclusive,
                } => events.retain(|event| {
                    u32::from(event.x) >= x_min
                        && u32::from(event.x) < x_max_exclusive
                        && u32::from(event.y) >= y_min
                        && u32::from(event.y) < y_max_exclusive
                }),
                FilterSpec::Polarity {
                    include_on,
                    include_off,
                } => events.retain(|event| if event.on { include_on } else { include_off }),
                FilterSpec::PerPixelRefractory { refractory_us } => {
                    let width = match usize::try_from(self.geometry.width()) {
                        Ok(width) => width,
                        Err(_) => return Err(FilterError::SensorGeometryOutOfBounds),
                    };
                    self.temporal
                        .apply_refractory(events, width, refractory_us)?;
                }
                FilterSpec::SpatiotemporalNeighbor {
                    time_window_us,
                    radius_px,
                    min_neighbors,
                } => self.temporal.apply_neighbor(
                    events,
                    self.geometry.width(),
                    self.geometry.height(),
                    time_window_us,
                    radius_px,
                    min_neighbors,
                )?,
            }
            let retained = events.len() as u64;
            stages.push(FilterStageCounts {
                kind: filter.kind(),
                input_count: input,
                retained_count: retained,
            });
        }
        self.last_input_us = last;
        Ok(FilterCounts {
            input_count,
            retained_count: events.len() as u64,
            stages,
        })
    }

    pub fn try_apply(
        &mut self,
        events: &mut Vec<NativeEvent>,
        generation: u64,
        seek: bool,
    ) -> Result<FilterCounts, FilterError> {
        self.apply(events, generation, seek)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::FilterKind;

    fn event(t_us: u64, x: u16, y: u16, on: bool) -> NativeEvent {
        NativeEvent { t_us, x, y, on }
    }

    fn pipeline(filters: Vec<FilterSpec>) -> Result<EventFilterPipeline, FilterError> {
        EventFilterPipeline::new(4, 3, filters)
    }

    fn test_error(message: &'static str) -> Box<dyn std::error::Error> {
        Box::new(std::io::Error::other(message))
    }

    #[test]
    fn temporal_spatial_and_polarity_filters_preserve_stage_counts()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut pipeline = pipeline(vec![
            FilterSpec::TemporalRange {
                start_us: 10,
                end_us_exclusive: 30,
            },
            FilterSpec::SpatialRoi {
                x_min: 1,
                y_min: 0,
                x_max_exclusive: 3,
                y_max_exclusive: 2,
            },
            FilterSpec::Polarity {
                include_on: true,
                include_off: false,
            },
        ])?;
        let mut events = vec![
            event(5, 1, 0, true),
            event(10, 1, 0, true),
            event(20, 2, 1, true),
            event(25, 2, 1, false),
            event(30, 1, 0, true),
        ];
        let counts = pipeline.apply(&mut events, 1, false)?;
        assert_eq!(counts.input_count, 5);
        assert_eq!(counts.retained_count, 2);
        let [temporal, spatial, polarity] = counts.stages.as_slice() else {
            return Err(test_error("expected three filter stage counts"));
        };
        assert_eq!(temporal.retained_count, 3);
        assert_eq!(spatial.retained_count, 3);
        assert_eq!(polarity.retained_count, 2);
        assert_eq!(events, vec![event(10, 1, 0, true), event(20, 2, 1, true)]);
        Ok(())
    }

    #[test]
    fn refractory_filters_per_pixel_and_advances_state_with_rejected_events()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut pipeline = pipeline(vec![FilterSpec::PerPixelRefractory { refractory_us: 10 }])?;
        let mut first = vec![
            event(0, 1, 1, true),
            event(3, 2, 1, false),
            event(5, 1, 1, true),
            event(10, 1, 1, true),
        ];
        let counts = pipeline.apply(&mut first, 1, false)?;
        assert_eq!(counts.retained_count, 2);
        assert_eq!(first, vec![event(0, 1, 1, true), event(3, 2, 1, false)]);
        let mut second = vec![event(12, 1, 1, true), event(13, 2, 1, true)];
        let counts = pipeline.apply(&mut second, 1, false)?;
        assert_eq!(counts.retained_count, 1);
        assert_eq!(second, vec![event(13, 2, 1, true)]);
        Ok(())
    }

    #[test]
    fn neighbor_filter_requires_nearby_events_and_excludes_same_timestamp()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut pipeline = pipeline(vec![FilterSpec::SpatiotemporalNeighbor {
            time_window_us: 10,
            radius_px: 1,
            min_neighbors: 2,
        }])?;
        let mut events = vec![
            event(100, 1, 1, true),
            event(101, 0, 1, true),
            event(102, 2, 1, true),
            event(105, 1, 1, false),
        ];
        let counts = pipeline.apply(&mut events, 1, false)?;
        assert_eq!(counts.retained_count, 1);
        assert_eq!(events, vec![event(105, 1, 1, false)]);
        Ok(())
    }

    #[test]
    fn seek_and_generation_changes_reset_temporal_state() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut pipeline = pipeline(vec![FilterSpec::PerPixelRefractory { refractory_us: 50 }])?;
        let mut events = vec![event(100, 0, 0, true)];
        assert_eq!(pipeline.apply(&mut events, 1, false)?.retained_count, 1);
        let mut events = vec![event(120, 0, 0, true)];
        assert_eq!(pipeline.apply(&mut events, 1, false)?.retained_count, 0);
        let mut events = vec![event(120, 0, 0, true)];
        assert_eq!(pipeline.apply(&mut events, 1, true)?.retained_count, 1);
        let mut events = vec![event(130, 0, 0, true)];
        assert_eq!(pipeline.apply(&mut events, 2, false)?.retained_count, 1);
        Ok(())
    }

    #[test]
    fn configure_rejects_duplicate_kinds_and_oversized_roi()
    -> Result<(), Box<dyn std::error::Error>> {
        let Err(duplicate_error) = EventFilterPipeline::try_new(
            4,
            3,
            vec![
                FilterSpec::Polarity {
                    include_on: true,
                    include_off: false,
                },
                FilterSpec::Polarity {
                    include_on: false,
                    include_off: true,
                },
            ],
        ) else {
            return Err(test_error("expected duplicate filter kind rejection"));
        };
        assert_eq!(
            duplicate_error,
            FilterError::DuplicateFilterKind(FilterKind::Polarity)
        );
        let Err(roi_error) = EventFilterPipeline::try_new(
            4,
            3,
            vec![FilterSpec::SpatialRoi {
                x_min: 0,
                y_min: 0,
                x_max_exclusive: 5,
                y_max_exclusive: 3,
            }],
        ) else {
            return Err(test_error("expected spatial ROI rejection"));
        };
        assert_eq!(roi_error, FilterError::SpatialRoiOutsideGeometry);
        Ok(())
    }

    #[test]
    fn combined_temporal_filters_keep_independent_state() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut pipeline = pipeline(vec![
            FilterSpec::PerPixelRefractory { refractory_us: 5 },
            FilterSpec::SpatiotemporalNeighbor {
                time_window_us: 10,
                radius_px: 1,
                min_neighbors: 1,
            },
        ])?;
        let mut events = vec![
            event(100, 0, 0, true),
            event(100, 1, 0, true),
            event(106, 0, 0, true),
            event(107, 1, 0, true),
        ];
        let counts = pipeline.apply(&mut events, 1, false)?;
        assert_eq!(counts.stages.len(), 2);
        assert_eq!(counts.retained_count, 2);
        Ok(())
    }

    #[test]
    fn apply_rejects_events_outside_sensor_geometry() -> Result<(), Box<dyn std::error::Error>> {
        let mut pipeline = pipeline(Vec::new())?;
        let mut events = vec![event(10, 3, 2, true), event(20, 4, 2, true)];
        let error = match pipeline.apply(&mut events, 1, false) {
            Ok(_) => return Err(test_error("expected an out-of-geometry event rejection")),
            Err(error) => error,
        };
        assert_eq!(
            error,
            FilterError::EventCoordinateOutsideGeometry { x: 4, y: 2 }
        );
        Ok(())
    }
}
