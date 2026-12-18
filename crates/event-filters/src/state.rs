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
        let mut invalid = None;
        events.retain(|event| {
            let pixel = usize::from(event.y)
                .checked_mul(width)
                .and_then(|row| row.checked_add(usize::from(event.x)));
            let Some(pixel) = pixel.filter(|pixel| *pixel < self.last.len()) else {
                invalid = Some((event.x, event.y));
                return false;
            };
            let previous = batch
                .get(&pixel)
                .copied()
                .or_else(|| match (self.seen.get(pixel), self.last.get(pixel)) {
                    (Some(true), Some(last)) => Some(*last),
                    _ => None,
                });
            batch.insert(pixel, event.t_us);
            previous.is_none_or(|previous| event.t_us.saturating_sub(previous) >= refractory_us)
        });
        if let Some((x, y)) = invalid {
            return Err(FilterError::EventCoordinateOutsideGeometry { x, y });
        }
        for (pixel, timestamp) in batch {
            let seen = match self.seen.get_mut(pixel) {
                Some(seen) => seen,
                None => return Err(FilterError::SensorGeometryOutOfBounds),
            };
            let last = match self.last.get_mut(pixel) {
                Some(last) => last,
                None => return Err(FilterError::SensorGeometryOutOfBounds),
            };
            if !*seen || *last < timestamp {
                *last = timestamp;
                *seen = true;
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
        let width_usize = match usize::try_from(width) {
            Ok(width) => width,
            Err(_) => return Err(FilterError::SensorGeometryOutOfBounds),
        };
        let height_usize = match usize::try_from(height) {
            Ok(height) => height,
            Err(_) => return Err(FilterError::SensorGeometryOutOfBounds),
        };
        let width_bound = i64::from(width);
        let height_bound = i64::from(height);
        let radius = i64::from(radius_px);
        let mut batch: HashMap<usize, (u64, Option<u64>)> = HashMap::new();
        let mut keep = Vec::with_capacity(events.len());
        for event in events.iter() {
            let mut neighbors = 0_u32;
            let x = i64::from(event.x);
            let y = i64::from(event.y);
            for delta_y in -radius..=radius {
                for delta_x in -radius..=radius {
                    if delta_x == 0 && delta_y == 0 {
                        continue;
                    }
                    let neighbor_x = x + delta_x;
                    let neighbor_y = y + delta_y;
                    if neighbor_x < 0
                        || neighbor_y < 0
                        || neighbor_x >= width_bound
                        || neighbor_y >= height_bound
                    {
                        continue;
                    }
                    let Ok(neighbor_x) = usize::try_from(neighbor_x) else {
                        continue;
                    };
                    let Ok(neighbor_y) = usize::try_from(neighbor_y) else {
                        continue;
                    };
                    let pixel = match neighbor_y
                        .checked_mul(width_usize)
                        .and_then(|row| row.checked_add(neighbor_x))
                    {
                        Some(pixel) => pixel,
                        None => continue,
                    };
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
                    if !has_neighbor {
                        let seen = match (self.seen.get(pixel), self.last.get(pixel)) {
                            (Some(true), Some(last)) => Some(*last),
                            _ => None,
                        };
                        if let Some(last) = seen {
                            let timestamp = if last == event.t_us {
                                match (
                                    matches!(self.previous_seen.get(pixel), Some(true)),
                                    self.previous.get(pixel).copied(),
                                ) {
                                    (true, Some(previous)) if previous < event.t_us => {
                                        Some(previous)
                                    }
                                    _ => None,
                                }
                            } else {
                                Some(last)
                            };
                            has_neighbor = timestamp.is_some_and(|timestamp| {
                                timestamp < event.t_us
                                    && event.t_us.saturating_sub(timestamp) <= time_window_us
                            });
                        }
                    }
                    if has_neighbor {
                        neighbors += 1;
                    }
                }
            }
            keep.push(neighbors >= u32::from(min_neighbors));
            let pixel = usize::from(event.y)
                .checked_mul(width_usize)
                .and_then(|row| row.checked_add(usize::from(event.x)));
            let Some(pixel) = pixel else {
                return Err(FilterError::EventCoordinateOutsideGeometry {
                    x: event.x,
                    y: event.y,
                });
            };
            let previous = batch.get(&pixel).map(|(last, _)| *last);
            batch.insert(pixel, (event.t_us, previous));
        }
        let mut keep = keep.into_iter();
        events.retain(|_| keep.next() == Some(true));
        for (pixel, (last, previous)) in batch {
            let Some(seen) = self.seen.get(pixel).copied() else {
                return Err(FilterError::SensorGeometryOutOfBounds);
            };
            let Some(last_seen) = self.last.get(pixel).copied() else {
                return Err(FilterError::SensorGeometryOutOfBounds);
            };
            if seen && last_seen >= last {
                continue;
            }
            let prior_last = if seen { Some(last_seen) } else { None };
            let prior_previous = match (
                matches!(self.previous_seen.get(pixel), Some(true)),
                self.previous.get(pixel).copied(),
            ) {
                (true, Some(previous)) => Some(previous),
                _ => None,
            };
            let mut new_previous = match (previous, prior_last) {
                (Some(previous), _) => Some(previous),
                (None, Some(last_seen)) => Some(last_seen),
                (None, None) => None,
            };
            let new_previous_seen = previous.is_some() || prior_last.is_some();
            if previous.is_none() && prior_last.is_none() {
                if let Some(prior_previous) = prior_previous {
                    new_previous = Some(prior_previous);
                }
            }
            let new_previous = match new_previous {
                Some(previous) => previous,
                None => 0,
            };
            match (
                self.previous.get_mut(pixel),
                self.previous_seen.get_mut(pixel),
                self.last.get_mut(pixel),
                self.seen.get_mut(pixel),
            ) {
                (Some(previous_slot), Some(previous_seen), Some(last_slot), Some(seen_slot)) => {
                    *previous_slot = new_previous;
                    *previous_seen = new_previous_seen;
                    *last_slot = last;
                    *seen_slot = true;
                }
                _ => return Err(FilterError::SensorGeometryOutOfBounds),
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
