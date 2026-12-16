use std::collections::HashMap;

use native_stream_types::NativeEvent;

use crate::filter::FilterError;

pub(crate) struct RefractoryState {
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

    fn apply(
        &mut self,
        events: &mut Vec<NativeEvent>,
        width: usize,
        refractory_us: u64,
    ) -> Result<(), FilterError> {
        let mut batch: HashMap<usize, u64> = HashMap::new();
        events.retain(|event| {
            let pixel = usize::from(event.y) * width + usize::from(event.x);
            let previous = batch
                .get(&pixel)
                .copied()
                .or_else(|| self.seen[pixel].then_some(self.last[pixel]));
            batch.insert(pixel, event.t_us);
            previous.is_none_or(|previous| event.t_us.saturating_sub(previous) >= refractory_us)
        });
        for (pixel, timestamp) in batch {
            if !self.seen[pixel] || self.last[pixel] < timestamp {
                self.last[pixel] = timestamp;
                self.seen[pixel] = true;
            }
        }
        Ok(())
    }
}

pub(crate) struct NeighborState {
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

    fn apply(
        &mut self,
        events: &mut Vec<NativeEvent>,
        width: u32,
        height: u32,
        time_window_us: u64,
        radius_px: u8,
        min_neighbors: u16,
    ) -> Result<(), FilterError> {
        let width_usize = width as usize;
        let radius = i32::from(radius_px);
        let width = i32::try_from(width).map_err(|_| FilterError::SensorGeometryOutOfBounds)?;
        let height = i32::try_from(height).map_err(|_| FilterError::SensorGeometryOutOfBounds)?;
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
                    let pixel = neighbor_y as usize * width_usize + neighbor_x as usize;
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
                    if !has_neighbor && self.seen[pixel] {
                        let timestamp = if self.last[pixel] == event.t_us {
                            self.previous_seen[pixel]
                                .then_some(self.previous[pixel])
                                .filter(|previous| *previous < event.t_us)
                        } else {
                            Some(self.last[pixel])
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
        let mut keep = keep.into_iter();
        events.retain(|_| keep.next().unwrap_or(false));
        for (pixel, (last, previous)) in batch {
            if !self.seen[pixel] || self.last[pixel] < last {
                let prior_last = self.seen[pixel].then_some(self.last[pixel]);
                let prior_previous = self.previous_seen[pixel].then_some(self.previous[pixel]);
                self.previous[pixel] = previous.or(prior_last).unwrap_or(0);
                self.previous_seen[pixel] = previous.is_some() || prior_last.is_some();
                self.last[pixel] = last;
                self.seen[pixel] = true;
                if previous.is_none() && prior_previous.is_some() && prior_last.is_none() {
                    self.previous[pixel] = prior_previous.unwrap_or(0);
                }
            }
        }
        Ok(())
    }
}

pub(crate) enum TemporalFilterState {
    Stateless,
    Refractory(RefractoryState),
    Neighbor(NeighborState),
    RefractoryAndNeighbor {
        refractory: RefractoryState,
        neighbor: NeighborState,
    },
}

impl TemporalFilterState {
    pub(crate) fn new(has_refractory: bool, has_neighbor: bool, pixels: usize) -> Self {
        match (has_refractory, has_neighbor) {
            (false, false) => Self::Stateless,
            (true, false) => Self::Refractory(RefractoryState::new(pixels)),
            (false, true) => Self::Neighbor(NeighborState::new(pixels)),
            (true, true) => Self::RefractoryAndNeighbor {
                refractory: RefractoryState::new(pixels),
                neighbor: NeighborState::new(pixels),
            },
        }
    }

    pub(crate) fn reset(&mut self) {
        match self {
            Self::Stateless => {}
            Self::Refractory(refractory) => refractory.reset(),
            Self::Neighbor(neighbor) => neighbor.reset(),
            Self::RefractoryAndNeighbor {
                refractory,
                neighbor,
            } => {
                refractory.reset();
                neighbor.reset();
            }
        }
    }

    pub(crate) fn apply_refractory(
        &mut self,
        events: &mut Vec<NativeEvent>,
        width: usize,
        refractory_us: u64,
    ) -> Result<(), FilterError> {
        match self {
            Self::Refractory(state)
            | Self::RefractoryAndNeighbor {
                refractory: state, ..
            } => state.apply(events, width, refractory_us),
            Self::Stateless | Self::Neighbor(_) => Err(FilterError::TemporalStateNotConfigured),
        }
    }

    pub(crate) fn apply_neighbor(
        &mut self,
        events: &mut Vec<NativeEvent>,
        width: u32,
        height: u32,
        time_window_us: u64,
        radius_px: u8,
        min_neighbors: u16,
    ) -> Result<(), FilterError> {
        match self {
            Self::Neighbor(state)
            | Self::RefractoryAndNeighbor {
                neighbor: state, ..
            } => state.apply(
                events,
                width,
                height,
                time_window_us,
                radius_px,
                min_neighbors,
            ),
            Self::Stateless | Self::Refractory(_) => Err(FilterError::TemporalStateNotConfigured),
        }
    }
}
