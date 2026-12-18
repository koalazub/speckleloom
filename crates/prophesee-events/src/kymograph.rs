use native_stream_types::{NativeEvent, SensorGeometry, SensorGeometryBounds, SensorGeometryError};
use rerun::{Image, RecordingStream, TextLog};
use std::mem::size_of;

pub(crate) const X_ENTITY: &str = "kymograph/x_time";
pub(crate) const Y_ENTITY: &str = "kymograph/y_time";
pub(crate) const STATUS_ENTITY: &str = "kymograph/status";

const MAX_TIME_BINS: usize = 1024;
const MIN_BIN_US: u64 = 1_000;
const MAX_RETAINED_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct KymographPlan {
    pub bin_us: u64,
    pub time_bins: usize,
    pub width: usize,
    pub height: usize,
}

impl KymographPlan {
    pub(crate) fn new(duration_us: u64, width: u32, height: u32) -> Result<Self, String> {
        let sensor = SensorGeometry::new_bounded(
            width,
            height,
            SensorGeometryBounds::new(u32::MAX, u64::MAX),
        )
        .map_err(|error| match error {
            SensorGeometryError::ZeroDimension { .. } => {
                "kymograph geometry must be nonempty".to_string()
            }
            other => other.to_string(),
        })?;
        let width = match usize::try_from(sensor.width()) {
            Ok(width) => width,
            Err(error) => return Err(format!("kymograph width exceeds usize: {error}")),
        };
        let height = match usize::try_from(sensor.height()) {
            Ok(height) => height,
            Err(error) => return Err(format!("kymograph height exceeds usize: {error}")),
        };
        let bin_us = duration_us.div_ceil(MAX_TIME_BINS as u64).max(MIN_BIN_US);
        let time_bins = match usize::try_from(duration_us.div_ceil(bin_us)) {
            Ok(time_bins) => time_bins.max(1),
            Err(error) => {
                return Err(format!(
                    "kymograph time-bin count overflows usize: {error}"
                ));
            }
        };
        let retained = time_bins
            .checked_mul(width.saturating_add(height))
            .and_then(|cells| cells.checked_mul(size_of::<u32>()))
            .ok_or_else(|| "kymograph retained size overflows usize".to_string())?;
        if retained > MAX_RETAINED_BYTES {
            return Err(format!(
                "kymograph would retain {retained} bytes; limit is {MAX_RETAINED_BYTES}"
            ));
        }
        Ok(Self {
            bin_us,
            time_bins,
            width,
            height,
        })
    }

    pub(crate) fn retained_bytes(self) -> usize {
        self.time_bins
            .saturating_mul(self.width.saturating_add(self.height))
            .saturating_mul(size_of::<u32>())
    }
}

pub(crate) struct KymographAccumulator {
    plan: KymographPlan,
    origin_us: u64,
    x_time: Vec<u32>,
    y_time: Vec<u32>,
    event_count: u64,
}

impl KymographAccumulator {
    pub(crate) fn new(
        origin_us: u64,
        final_us: u64,
        width: u32,
        height: u32,
    ) -> Result<Self, String> {
        let plan = KymographPlan::new(final_us.saturating_sub(origin_us), width, height)?;
        Ok(Self {
            plan,
            origin_us,
            x_time: vec![0; plan.time_bins.saturating_mul(plan.width)],
            y_time: vec![0; plan.time_bins.saturating_mul(plan.height)],
            event_count: 0,
        })
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        self.plan.retained_bytes()
    }

    pub(crate) fn push(&mut self, event: NativeEvent) -> Result<(), String> {
        let x = usize::from(event.x);
        let y = usize::from(event.y);
        if x >= self.plan.width || y >= self.plan.height {
            return Err("decoded event coordinate exceeds kymograph geometry".into());
        }
        let time_bin = match usize::try_from(
            event.t_us.saturating_sub(self.origin_us) / self.plan.bin_us,
        ) {
            Ok(time_bin) => time_bin.min(self.plan.time_bins.saturating_sub(1)),
            Err(error) => {
                return Err(format!("kymograph time bin overflows usize: {error}"));
            }
        };
        let x_index = time_bin
            .checked_mul(self.plan.width)
            .and_then(|base| base.checked_add(x))
            .ok_or_else(|| "kymograph x index overflows usize".to_string())?;
        let y_index = time_bin
            .checked_mul(self.plan.height)
            .and_then(|base| base.checked_add(y))
            .ok_or_else(|| "kymograph y index overflows usize".to_string())?;
        let x_cell = self
            .x_time
            .get_mut(x_index)
            .ok_or_else(|| "kymograph x index exceeds retained buffer".to_string())?;
        *x_cell = x_cell.saturating_add(1);
        let y_cell = self
            .y_time
            .get_mut(y_index)
            .ok_or_else(|| "kymograph y index exceeds retained buffer".to_string())?;
        *y_cell = y_cell.saturating_add(1);
        self.event_count = self.event_count.saturating_add(1);
        Ok(())
    }

    pub(crate) fn log(
        &self,
        rec: &RecordingStream,
        timeline: &'static str,
        time_us: i64,
    ) -> Result<(), String> {
        rec.set_time_sequence(timeline, time_us);
        let x_resolution = [
            match u32::try_from(self.plan.width) {
                Ok(width) => width,
                Err(error) => {
                    return Err(format!("kymograph width exceeds u32: {error}"));
                }
            },
            match u32::try_from(self.plan.time_bins) {
                Ok(time_bins) => time_bins,
                Err(error) => {
                    return Err(format!("kymograph time bins exceed u32: {error}"));
                }
            },
        ];
        let x_image = Image::from_rgb24(
            render_density(&self.x_time, self.plan.width, self.plan.time_bins),
            x_resolution,
        );
        if let Err(error) = rec.log_static(X_ENTITY, &x_image) {
            return Err(format!("cannot log kymograph x-time image: {error}"));
        }
        let y_resolution = [
            match u32::try_from(self.plan.height) {
                Ok(height) => height,
                Err(error) => {
                    return Err(format!("kymograph height exceeds u32: {error}"));
                }
            },
            match u32::try_from(self.plan.time_bins) {
                Ok(time_bins) => time_bins,
                Err(error) => {
                    return Err(format!("kymograph time bins exceed u32: {error}"));
                }
            },
        ];
        let y_image = Image::from_rgb24(
            render_density(&self.y_time, self.plan.height, self.plan.time_bins),
            y_resolution,
        );
        if let Err(error) = rec.log_static(Y_ENTITY, &y_image) {
            return Err(format!("cannot log kymograph y-time image: {error}"));
        }
        rec.log_static(
            STATUS_ENTITY,
            &TextLog::new(format!(
                "kymograph · events={} · bin_us={} · time_bins={} · x_bins={} · y_bins={} · retained_bytes={} · log1p density, rows are time, descriptive only; no calibration or contact claim",
                self.event_count,
                self.plan.bin_us,
                self.plan.time_bins,
                self.plan.width,
                self.plan.height,
                self.retained_bytes()
            )),
        )
        .map_err(|error| format!("cannot log kymograph status: {error}"))
    }
}

fn render_density(counts: &[u32], width: usize, height: usize) -> Vec<u8> {
    let max = counts.iter().copied().max().unwrap_or(0);
    let denominator = (f64::from(max) + 1.0).ln();
    let mut rgb = Vec::with_capacity(width.saturating_mul(height).saturating_mul(3));
    for &count in counts {
        if count == 0 {
            rgb.extend_from_slice(&[14, 20, 30]);
            continue;
        }
        let density = ((f64::from(count) + 1.0).ln() / denominator).clamp(0.0, 1.0);
        rgb.push((30.0 + 225.0 * density) as u8);
        rgb.push((40.0 + 180.0 * density) as u8);
        rgb.push((60.0 + 150.0 * density) as u8);
    }
    rgb
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(t_us: u64, x: u16, y: u16) -> NativeEvent {
        NativeEvent {
            t_us,
            x,
            y,
            on: true,
        }
    }

    #[test]
    fn plan_bounds_time_bins_and_retained_bytes() {
        let plan = KymographPlan::new(10_000_000, 1280, 720).unwrap();
        assert!(plan.time_bins <= MAX_TIME_BINS);
        assert!(plan.bin_us >= MIN_BIN_US);
        assert!(plan.retained_bytes() <= MAX_RETAINED_BYTES);
    }

    #[test]
    fn accumulator_bins_events_by_time_and_axis() {
        let mut accumulator = KymographAccumulator::new(1_000, 4_000, 4, 3).unwrap();
        accumulator.push(event(1_000, 1, 2)).unwrap();
        accumulator.push(event(2_100, 3, 1)).unwrap();
        accumulator.push(event(3_900, 0, 0)).unwrap();
        assert_eq!(accumulator.event_count, 3);
        assert_eq!(accumulator.plan.bin_us, 1_000);
        assert_eq!(accumulator.plan.time_bins, 3);
        assert_eq!(accumulator.x_time[1], 1);
        assert_eq!(accumulator.x_time[7], 1);
        assert_eq!(accumulator.x_time[8], 1);
        assert_eq!(accumulator.y_time[2], 1);
        assert_eq!(accumulator.y_time[4], 1);
        assert_eq!(accumulator.y_time[6], 1);
    }

    #[test]
    fn accumulator_rejects_coordinates_outside_geometry() {
        let mut accumulator = KymographAccumulator::new(0, 1_000, 2, 2).unwrap();
        assert!(accumulator.push(event(0, 2, 0)).is_err());
        assert!(accumulator.push(event(0, 0, 2)).is_err());
    }
}
