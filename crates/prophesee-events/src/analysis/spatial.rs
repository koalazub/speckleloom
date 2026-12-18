use std::{collections::BinaryHeap, mem::size_of};

use native_stream_types::NativeEvent;

use crate::signals::SignalConfig;
use crate::visuals::retained_budget_bytes as visual_retained_budget_bytes;

use crate::DeviceGeometry;

use super::config::{
    MAX_CELL_POINTS, MAX_PENDING_ANALYSIS_BYTES, MAX_SPATIAL_FRAMES,
    MAX_SPATIAL_POINTS_PER_RECORDING, MAX_WINDOW_EVENTS, MAX_XY_POINTS, MIN_SPATIAL_CADENCE_US,
    NO_CELL_SLOT, RERUN_PIPELINE_BYTES, SPATIAL_ESTIMATED_POINT_BYTES, SPATIAL_POINT_FANOUT,
    SPATIAL_SCRATCH_BYTES,
};

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct CellAge {
    pub(super) last_on_us: u64,
    pub(super) last_off_us: u64,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct SpatialPlan {
    pub(super) cadence_us: u64,
    pub(super) frames_planned_max: u64,
    pub(super) points_per_polarity_view: usize,
}

impl SpatialPlan {
    pub(super) fn new(
        origin_us: Option<u64>,
        final_sensor_us: Option<u64>,
        soft_budget_bytes: u64,
    ) -> Result<Self, String> {
        let duration_us = match (origin_us, final_sensor_us) {
            (Some(origin), Some(end)) => end.checked_sub(origin).ok_or_else(|| {
                "final sensor timestamp precedes the exact recording origin".to_string()
            })?,
            _ => 0,
        };
        let max_intervals = MAX_SPATIAL_FRAMES.saturating_sub(1).max(1);
        let duration_cadence_us = duration_us.div_ceil(max_intervals);
        let cadence_us = MIN_SPATIAL_CADENCE_US.max(duration_cadence_us).max(1);
        let frames_planned_max = if origin_us.is_some() && final_sensor_us.is_some() {
            duration_us.div_ceil(cadence_us) + 1
        } else {
            0
        };
        let frames_for_budget = frames_planned_max.max(1);
        let point_byte_budget = (soft_budget_bytes
            / frames_for_budget
            / SPATIAL_POINT_FANOUT
            / SPATIAL_ESTIMATED_POINT_BYTES)
            .max(1);
        let cumulative_point_budget =
            (MAX_SPATIAL_POINTS_PER_RECORDING / frames_for_budget / SPATIAL_POINT_FANOUT).max(1);
        let points_per_polarity_view = usize::try_from(
            point_byte_budget
                .min(cumulative_point_budget)
                .min((MAX_CELL_POINTS / 2) as u64),
        )
        .unwrap_or(MAX_CELL_POINTS / 2);
        Ok(Self {
            cadence_us,
            frames_planned_max,
            points_per_polarity_view,
        })
    }
}

pub(super) struct CellIndexSet {
    slots: Vec<u32>,
    pub(super) indices: Vec<u32>,
}

impl CellIndexSet {
    pub(super) fn new(pixels: usize) -> Self {
        Self {
            slots: vec![NO_CELL_SLOT; pixels],
            indices: Vec::with_capacity(pixels),
        }
    }

    pub(super) fn insert(&mut self, index: usize) -> Result<(), String> {
        let Some(&existing) = self.slots.get(index) else {
            return Err(format!(
                "sensor cell index {index} exceeds cell index set bounds"
            ));
        };
        if existing != NO_CELL_SLOT {
            return Ok(());
        }
        let index_u32 = u32::try_from(index)
            .map_err(|error| format!("sensor cell index exceeds uint32: {error}"))?;
        let slot = u32::try_from(self.indices.len())
            .map_err(|error| format!("sensor cell index set exceeds uint32: {error}"))?;
        self.indices.push(index_u32);
        let Some(slot_entry) = self.slots.get_mut(index) else {
            return Err(format!(
                "sensor cell index {index} exceeds cell index set bounds"
            ));
        };
        *slot_entry = slot;
        Ok(())
    }

    pub(super) fn remove(&mut self, index: usize) -> Result<(), String> {
        let Some(&slot) = self.slots.get(index) else {
            return Err(format!(
                "sensor cell index {index} exceeds cell index set bounds"
            ));
        };
        if slot == NO_CELL_SLOT {
            return Ok(());
        }
        let slot = slot as usize;
        let Some(slot_entry) = self.slots.get_mut(index) else {
            return Err(format!(
                "sensor cell index {index} exceeds cell index set bounds"
            ));
        };
        *slot_entry = NO_CELL_SLOT;
        let Some(last) = self.indices.pop() else {
            return Ok(());
        };
        if slot < self.indices.len() {
            let Some(entry) = self.indices.get_mut(slot) else {
                return Err(format!(
                    "sensor cell slot {slot} exceeds cell index set bounds"
                ));
            };
            *entry = last;
            let Some(last_entry) = self.slots.get_mut(last as usize) else {
                return Err(format!(
                    "sensor cell index {last} exceeds cell index set bounds"
                ));
            };
            *last_entry = slot as u32;
        }
        Ok(())
    }

    pub(super) fn len(&self) -> usize {
        self.indices.len()
    }
}

pub(super) fn sample_cell_indices(
    cells: &CellIndexSet,
    geometry: DeviceGeometry,
    boundary_us: u64,
    on: bool,
    limit: usize,
) -> Vec<usize> {
    let width = geometry.width as usize;
    let mut selected = BinaryHeap::<(u64, u32)>::with_capacity(limit);
    for &index in &cells.indices {
        let index_usize = index as usize;
        let event = NativeEvent {
            t_us: boundary_us,
            x: (index_usize % width) as u16,
            y: (index_usize / width) as u16,
            on,
        };
        let candidate = (sample_priority(event, u64::from(index)), index);
        if selected.len() < limit {
            selected.push(candidate);
        } else if selected.peek().is_some_and(|last| candidate < *last) {
            selected.pop();
            selected.push(candidate);
        }
    }
    let mut indices = selected
        .into_iter()
        .map(|(_, index)| index as usize)
        .collect::<Vec<_>>();
    indices.sort_unstable();
    indices
}

pub(super) fn sample_priority(event: NativeEvent, ordinal: u64) -> u64 {
    let seed = event.t_us
        ^ (u64::from(event.x) << 17)
        ^ (u64::from(event.y) << 33)
        ^ (if event.on { 1_u64 } else { 0 }) << 63
        ^ ordinal.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mut value = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

pub(super) fn retained_budget_bytes(pixels: usize, signal: SignalConfig) -> u64 {
    (pixels
        .saturating_mul(size_of::<u32>() * 10 + size_of::<CellAge>())
        .saturating_add(MAX_WINDOW_EVENTS.saturating_mul(size_of::<NativeEvent>()))
        .saturating_add(MAX_PENDING_ANALYSIS_BYTES)
        .saturating_add(
            MAX_XY_POINTS.saturating_mul(size_of::<NativeEvent>() + size_of::<(u64, u64)>()),
        )
        .saturating_add(RERUN_PIPELINE_BYTES as usize)
        .saturating_add(SPATIAL_SCRATCH_BYTES as usize)
        .saturating_add(signal.retained_bytes()) as u64)
        .saturating_add(visual_retained_budget_bytes(pixels))
}

#[cfg(test)]
mod tests {
    use super::{CellIndexSet, SpatialPlan, sample_cell_indices};
    use crate::DeviceGeometry;

    #[test]
    fn spatial_plan_bounds_cadence_frames_and_points_without_io() {
        let plan = SpatialPlan::new(Some(1_000), Some(3_601_001_000), 64 * 1024 * 1024).unwrap();
        assert!(plan.frames_planned_max <= 120);
        assert!(plan.cadence_us >= 250_000);
        assert!(plan.points_per_polarity_view > 0);
        assert!(plan.points_per_polarity_view <= 2_048);
        let empty = SpatialPlan::new(None, None, 64 * 1024 * 1024).unwrap();
        assert_eq!(empty.frames_planned_max, 0);
        assert!(
            SpatialPlan::new(Some(10), Some(9), 64 * 1024 * 1024)
                .unwrap_err()
                .contains("precedes")
        );
    }

    #[test]
    fn sampled_cells_remain_sorted_and_bounded() {
        let geometry = DeviceGeometry {
            width: 4,
            height: 3,
        };
        let mut cells = CellIndexSet::new(12);
        for index in [0, 3, 7, 11] {
            cells.insert(index).unwrap();
        }
        let sampled = sample_cell_indices(&cells, geometry, 1_000, true, 2);
        assert_eq!(sampled.len(), 2);
        assert!(sampled.windows(2).all(|pair| pair[0] < pair[1]));
        cells
            .remove(7)
            .expect("remove inserted spatial cell from index set");
        assert_eq!(cells.len(), 3);
    }
}
