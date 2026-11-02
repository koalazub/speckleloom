use std::collections::HashMap;

use native_stream_types::NativeEvent;

pub const MAX_FILTER_COUNT: usize = 5;
pub const MAX_SENSOR_COORDINATE: u32 = 1 << 16;
pub const MAX_SENSOR_PIXELS: u64 = 64_000_000;
pub const MAX_STATE_SENSOR_PIXELS: u64 = 2_097_152;
pub const MAX_FILTER_STATE_BYTES: u64 = 48 * 1024 * 1024;
pub const MAX_NEIGHBOR_RADIUS: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterKind {
    TemporalRange,
    SpatialRoi,
    Polarity,
    PerPixelRefractory,
    SpatiotemporalNeighbor,
}

#[derive(Clone, Debug, PartialEq, Eq)]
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

    fn validate(&self, width: u32, height: u32) -> Result<(), String> {
        match self {
            Self::TemporalRange {
                start_us,
                end_us_exclusive,
            } => {
                if *end_us_exclusive <= u128::from(*start_us) || *end_us_exclusive == 0 {
                    return Err("end_us_exclusive must be greater than start_us".into());
                }
            }
            Self::SpatialRoi {
                x_min,
                y_min,
                x_max_exclusive,
                y_max_exclusive,
            } => {
                if *x_max_exclusive <= *x_min || *y_max_exclusive <= *y_min {
                    return Err("spatial ROI must have positive width and height".into());
                }
                if *x_max_exclusive > width || *y_max_exclusive > height {
                    return Err("spatial ROI exceeds sensor geometry".into());
                }
            }
            Self::Polarity { .. } => {}
            Self::PerPixelRefractory { refractory_us } => {
                if *refractory_us == 0 {
                    return Err("refractory_us must be positive".into());
                }
            }
            Self::SpatiotemporalNeighbor {
                time_window_us,
                radius_px,
                min_neighbors,
            } => {
                if *time_window_us == 0 {
                    return Err("time_window_us must be positive".into());
                }
                if *radius_px == 0 || *radius_px > MAX_NEIGHBOR_RADIUS {
                    return Err(format!(
                        "radius_px must be between 1 and {MAX_NEIGHBOR_RADIUS}"
                    ));
                }
                let limit = (2 * u32::from(*radius_px) + 1).pow(2) - 1;
                if u32::from(*min_neighbors) == 0 || u32::from(*min_neighbors) > limit {
                    return Err(format!("min_neighbors must be between 1 and {limit}"));
                }
            }
        }
        Ok(())
    }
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

struct RefractoryState {
    last: Vec<u64>,
    seen: Vec<bool>,
}

impl RefractoryState {
    fn new(pixels: usize) -> Self {
        Self {
            last: vec![0; pixels],
            seen: vec![false; pixels],
        }
    }

    fn reset(&mut self) {
        self.last.fill(0);
        self.seen.fill(false);
    }
}

struct NeighborState {
    last: Vec<u64>,
    previous: Vec<u64>,
    seen: Vec<bool>,
    previous_seen: Vec<bool>,
}

impl NeighborState {
    fn new(pixels: usize) -> Self {
        Self {
            last: vec![0; pixels],
            previous: vec![0; pixels],
            seen: vec![false; pixels],
            previous_seen: vec![false; pixels],
        }
    }

    fn reset(&mut self) {
        self.last.fill(0);
        self.previous.fill(0);
        self.seen.fill(false);
        self.previous_seen.fill(false);
    }
}

pub struct EventFilterPipeline {
    width: u32,
    height: u32,
    pixels: usize,
    filters: Vec<FilterSpec>,
    refractory: Option<RefractoryState>,
    neighbor: Option<NeighborState>,
    last_input_us: Option<u64>,
    generation: Option<u64>,
}

impl EventFilterPipeline {
    pub fn new(width: u32, height: u32, filters: Vec<FilterSpec>) -> Result<Self, String> {
        let pixels = u64::from(width)
            .checked_mul(u64::from(height))
            .ok_or("sensor geometry overflows")?;
        if width == 0
            || height == 0
            || width > MAX_SENSOR_COORDINATE
            || height > MAX_SENSOR_COORDINATE
            || pixels > MAX_SENSOR_PIXELS
        {
            return Err("sensor geometry is outside the analysis bounds".into());
        }
        let pixels = usize::try_from(pixels).map_err(|error| error.to_string())?;
        let mut pipeline = Self {
            width,
            height,
            pixels,
            filters: Vec::new(),
            refractory: None,
            neighbor: None,
            last_input_us: None,
            generation: None,
        };
        pipeline.configure(filters)?;
        Ok(pipeline)
    }

    pub fn filters(&self) -> &[FilterSpec] {
        &self.filters
    }

    pub fn configure(&mut self, filters: Vec<FilterSpec>) -> Result<(), String> {
        if filters.len() > MAX_FILTER_COUNT {
            return Err("filter pipeline exceeds the supported filter count".into());
        }
        let mut kinds = Vec::with_capacity(filters.len());
        for filter in &filters {
            filter.validate(self.width, self.height)?;
            let kind = filter.kind();
            if kinds.contains(&kind) {
                return Err("a filter type may appear only once in the pipeline".into());
            }
            kinds.push(kind);
        }
        let has_refractory = kinds.contains(&FilterKind::PerPixelRefractory);
        let has_neighbor = kinds.contains(&FilterKind::SpatiotemporalNeighbor);
        if (has_refractory || has_neighbor) && self.pixels as u64 > MAX_STATE_SENSOR_PIXELS {
            return Err("temporal filters exceed the bounded sensor-state size".into());
        }
        let state_bytes = self.pixels as u64
            * (std::mem::size_of::<u64>() as u64 + std::mem::size_of::<bool>() as u64)
            * (u64::from(has_refractory) + 2 * u64::from(has_neighbor));
        if state_bytes > MAX_FILTER_STATE_BYTES {
            return Err("filter temporal state exceeds its byte budget".into());
        }
        self.filters = filters;
        self.refractory = has_refractory.then(|| RefractoryState::new(self.pixels));
        self.neighbor = has_neighbor.then(|| NeighborState::new(self.pixels));
        self.reset();
        Ok(())
    }

    pub fn reset(&mut self) {
        self.last_input_us = None;
        self.generation = None;
        if let Some(state) = self.refractory.as_mut() {
            state.reset();
        }
        if let Some(state) = self.neighbor.as_mut() {
            state.reset();
        }
    }

    pub fn apply(
        &mut self,
        events: &mut Vec<NativeEvent>,
        generation: u64,
        seek: bool,
    ) -> Result<FilterCounts, String> {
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
        let input_count = events.len() as u64;
        let filters = self.filters.clone();
        let mut stages = Vec::with_capacity(filters.len());
        for filter in &filters {
            let input = events.len() as u64;
            match filter {
                FilterSpec::TemporalRange {
                    start_us,
                    end_us_exclusive,
                } => events.retain(|event| {
                    let timestamp = u128::from(event.t_us);
                    timestamp >= u128::from(*start_us) && timestamp < *end_us_exclusive
                }),
                FilterSpec::SpatialRoi {
                    x_min,
                    y_min,
                    x_max_exclusive,
                    y_max_exclusive,
                } => events.retain(|event| {
                    u32::from(event.x) >= *x_min
                        && u32::from(event.x) < *x_max_exclusive
                        && u32::from(event.y) >= *y_min
                        && u32::from(event.y) < *y_max_exclusive
                }),
                FilterSpec::Polarity {
                    include_on,
                    include_off,
                } => events.retain(|event| if event.on { *include_on } else { *include_off }),
                FilterSpec::PerPixelRefractory { refractory_us } => {
                    self.apply_refractory(events, *refractory_us)?
                }
                FilterSpec::SpatiotemporalNeighbor {
                    time_window_us,
                    radius_px,
                    min_neighbors,
                } => self.apply_neighbor(events, *time_window_us, *radius_px, *min_neighbors)?,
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

    fn apply_refractory(
        &mut self,
        events: &mut Vec<NativeEvent>,
        refractory_us: u64,
    ) -> Result<(), String> {
        let width = self.width as usize;
        let state = self
            .refractory
            .as_mut()
            .ok_or("refractory state is not configured")?;
        let mut batch: HashMap<usize, u64> = HashMap::new();
        events.retain(|event| {
            let pixel = usize::from(event.y) * width + usize::from(event.x);
            let previous = batch
                .get(&pixel)
                .copied()
                .or_else(|| state.seen[pixel].then_some(state.last[pixel]));
            batch.insert(pixel, event.t_us);
            previous.is_none_or(|previous| event.t_us.saturating_sub(previous) >= refractory_us)
        });
        for (pixel, timestamp) in batch {
            if !state.seen[pixel] || state.last[pixel] < timestamp {
                state.last[pixel] = timestamp;
                state.seen[pixel] = true;
            }
        }
        Ok(())
    }

    fn apply_neighbor(
        &mut self,
        events: &mut Vec<NativeEvent>,
        time_window_us: u64,
        radius_px: u8,
        min_neighbors: u16,
    ) -> Result<(), String> {
        let width_usize = self.width as usize;
        let state = self
            .neighbor
            .as_mut()
            .ok_or("neighbor state is not configured")?;
        let radius = i32::from(radius_px);
        let width = i32::try_from(self.width).map_err(|error| error.to_string())?;
        let height = i32::try_from(self.height).map_err(|error| error.to_string())?;
        let mut batch: HashMap<usize, (u64, Option<u64>)> = HashMap::new();
        let mut keep = Vec::with_capacity(events.len());
        for event in events.iter() {
            let mut neighbors = 0_u32;
            let x = i32::from(event.x);
            let y = i32::from(event.y);
            for delta_y in -radius..=radius {
                for delta_x in -radius..=radius {
                    if delta_x == 0 && delta_y == 0 {
                        continue;
                    }
                    let neighbor_x = x + delta_x;
                    let neighbor_y = y + delta_y;
                    if neighbor_x < 0
                        || neighbor_y < 0
                        || neighbor_x >= width
                        || neighbor_y >= height
                    {
                        continue;
                    }
                    let pixel = neighbor_y as usize * self.width as usize + neighbor_x as usize;
                    let batch_timestamp = batch.get(&pixel).and_then(|(last, previous)| {
                        if *last < event.t_us {
                            Some(*last)
                        } else if *last == event.t_us {
                            previous.filter(|previous| *previous < event.t_us)
                        } else {
                            None
                        }
                    });
                    let mut has_neighbor = batch_timestamp.is_some_and(|timestamp| {
                        event.t_us.saturating_sub(timestamp) <= time_window_us
                    });
                    if !has_neighbor && state.seen[pixel] {
                        let timestamp = if state.last[pixel] == event.t_us {
                            state.previous_seen[pixel]
                                .then_some(state.previous[pixel])
                                .filter(|previous| *previous < event.t_us)
                        } else {
                            Some(state.last[pixel])
                        };
                        has_neighbor = timestamp.is_some_and(|timestamp| {
                            timestamp < event.t_us
                                && event.t_us.saturating_sub(timestamp) <= time_window_us
                        });
                    }
                    if has_neighbor {
                        neighbors += 1;
                    }
                }
            }
            keep.push(neighbors >= u32::from(min_neighbors));
            let pixel = usize::from(event.y) * width_usize + usize::from(event.x);
            let previous = batch.get(&pixel).map(|(last, _)| *last);
            batch.insert(pixel, (event.t_us, previous));
        }
        let mut index = 0;
        events.retain(|_| {
            let keep = keep[index];
            index += 1;
            keep
        });
        for (pixel, (last, previous)) in batch {
            if !state.seen[pixel] || state.last[pixel] < last {
                let prior_last = state.seen[pixel].then_some(state.last[pixel]);
                let prior_previous = state.previous_seen[pixel].then_some(state.previous[pixel]);
                state.previous[pixel] = previous.or(prior_last).unwrap_or(0);
                state.previous_seen[pixel] = previous.is_some() || prior_last.is_some();
                state.last[pixel] = last;
                state.seen[pixel] = true;
                if previous.is_none() && prior_previous.is_some() && prior_last.is_none() {
                    state.previous[pixel] = prior_previous.unwrap_or(0);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(t_us: u64, x: u16, y: u16, on: bool) -> NativeEvent {
        NativeEvent { t_us, x, y, on }
    }

    fn pipeline(filters: Vec<FilterSpec>) -> EventFilterPipeline {
        EventFilterPipeline::new(4, 3, filters).unwrap()
    }

    #[test]
    fn temporal_spatial_and_polarity_filters_preserve_stage_counts() {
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
        ]);
        let mut events = vec![
            event(5, 1, 0, true),
            event(10, 1, 0, true),
            event(20, 2, 1, true),
            event(25, 2, 1, false),
            event(30, 1, 0, true),
        ];
        let counts = pipeline.apply(&mut events, 1, false).unwrap();
        assert_eq!(counts.input_count, 5);
        assert_eq!(counts.retained_count, 2);
        assert_eq!(counts.stages[0].retained_count, 3);
        assert_eq!(counts.stages[1].retained_count, 3);
        assert_eq!(counts.stages[2].retained_count, 2);
        assert_eq!(events, vec![event(10, 1, 0, true), event(20, 2, 1, true)]);
    }

    #[test]
    fn refractory_filters_per_pixel_and_advances_state_with_rejected_events() {
        let mut pipeline = pipeline(vec![FilterSpec::PerPixelRefractory { refractory_us: 10 }]);
        let mut first = vec![
            event(0, 1, 1, true),
            event(3, 2, 1, false),
            event(5, 1, 1, true),
            event(10, 1, 1, true),
        ];
        let counts = pipeline.apply(&mut first, 1, false).unwrap();
        assert_eq!(counts.retained_count, 2);
        assert_eq!(first, vec![event(0, 1, 1, true), event(3, 2, 1, false)]);
        let mut second = vec![event(12, 1, 1, true), event(13, 2, 1, true)];
        let counts = pipeline.apply(&mut second, 1, false).unwrap();
        assert_eq!(counts.retained_count, 1);
        assert_eq!(second, vec![event(13, 2, 1, true)]);
    }

    #[test]
    fn neighbor_filter_requires_nearby_events_and_excludes_same_timestamp() {
        let mut pipeline = pipeline(vec![FilterSpec::SpatiotemporalNeighbor {
            time_window_us: 10,
            radius_px: 1,
            min_neighbors: 2,
        }]);
        let mut events = vec![
            event(100, 1, 1, true),
            event(101, 0, 1, true),
            event(102, 2, 1, true),
            event(105, 1, 1, false),
        ];
        let counts = pipeline.apply(&mut events, 1, false).unwrap();
        assert_eq!(counts.retained_count, 1);
        assert_eq!(events, vec![event(105, 1, 1, false)]);
    }

    #[test]
    fn seek_and_generation_changes_reset_temporal_state() {
        let mut pipeline = pipeline(vec![FilterSpec::PerPixelRefractory { refractory_us: 50 }]);
        let mut events = vec![event(100, 0, 0, true)];
        assert_eq!(
            pipeline
                .apply(&mut events, 1, false)
                .unwrap()
                .retained_count,
            1
        );
        let mut events = vec![event(120, 0, 0, true)];
        assert_eq!(
            pipeline
                .apply(&mut events, 1, false)
                .unwrap()
                .retained_count,
            0
        );
        let mut events = vec![event(120, 0, 0, true)];
        assert_eq!(
            pipeline.apply(&mut events, 1, true).unwrap().retained_count,
            1
        );
        let mut events = vec![event(130, 0, 0, true)];
        assert_eq!(
            pipeline
                .apply(&mut events, 2, false)
                .unwrap()
                .retained_count,
            1
        );
    }

    #[test]
    fn configure_rejects_duplicate_kinds_and_oversized_roi() {
        assert!(
            EventFilterPipeline::new(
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
            )
            .is_err()
        );
        assert!(
            EventFilterPipeline::new(
                4,
                3,
                vec![FilterSpec::SpatialRoi {
                    x_min: 0,
                    y_min: 0,
                    x_max_exclusive: 5,
                    y_max_exclusive: 3,
                }],
            )
            .is_err()
        );
    }
}
