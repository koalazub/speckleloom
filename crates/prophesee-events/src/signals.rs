use std::{collections::VecDeque, mem::size_of};

use native_stream_types::NativeEvent;

pub const SIGNAL_WINDOW_US: u64 = 100_000;
pub const SIGNAL_BIN_US: u64 = 10_000;
pub const SIGNAL_GRID_COLUMNS: usize = 32;
pub const SIGNAL_GRID_ROWS: usize = 18;
pub const SIGNAL_MIN_TOTAL_EVENTS: u64 = 64;
pub const SIGNAL_MIN_POLARITY_EVENTS: u64 = 16;
pub const SIGNAL_MIN_CELL_EVENTS: u32 = 16;
pub const SIGNAL_MAX_RETAINED_BYTES: usize = 16 * 1024 * 1024;
pub const SIGNAL_MIN_AXIS_ANISOTROPY: f32 = 0.05;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignalConfig {
    pub window_us: u64,
    pub bin_us: u64,
    pub columns: usize,
    pub rows: usize,
    pub min_total_events: u64,
    pub min_polarity_events: u64,
    pub min_cell_events: u32,
}

impl SignalConfig {
    pub const DEFAULT: Self = Self {
        window_us: SIGNAL_WINDOW_US,
        bin_us: SIGNAL_BIN_US,
        columns: SIGNAL_GRID_COLUMNS,
        rows: SIGNAL_GRID_ROWS,
        min_total_events: SIGNAL_MIN_TOTAL_EVENTS,
        min_polarity_events: SIGNAL_MIN_POLARITY_EVENTS,
        min_cell_events: SIGNAL_MIN_CELL_EVENTS,
    };

    pub fn new(window_us: u64, bin_us: u64, columns: usize, rows: usize) -> Self {
        Self {
            window_us,
            bin_us,
            columns,
            rows,
            ..Self::DEFAULT
        }
    }

    pub fn validate(self) -> Result<Self, String> {
        if self.window_us == 0 || self.bin_us == 0 {
            return Err("signal window and bin must be positive microseconds".into());
        }
        if !self.window_us.is_multiple_of(self.bin_us) {
            return Err("signal window must be a whole number of signal bins".into());
        }
        let bins = self.window_us / self.bin_us;
        if bins == 0 || bins > 1_024 {
            return Err("signal window must contain between one and 1024 bins".into());
        }
        let cells = self
            .columns
            .checked_mul(self.rows)
            .ok_or_else(|| "signal grid cell count overflows usize".to_string())?;
        if self.columns == 0 || self.rows == 0 || cells > 16_384 {
            return Err("signal grid must be nonempty and at most 16384 cells".into());
        }
        if self.min_total_events == 0 || self.min_polarity_events == 0 {
            return Err("signal minimum event counts must be positive".into());
        }
        if self.min_cell_events == 0 {
            return Err("signal minimum cell events must be positive".into());
        }
        let retained = self.retained_bytes();
        if retained > SIGNAL_MAX_RETAINED_BYTES {
            return Err(format!(
                "signal configuration would retain {retained} bytes; limit is {SIGNAL_MAX_RETAINED_BYTES}"
            ));
        }
        Ok(self)
    }

    pub fn bins_per_window(self) -> usize {
        (self.window_us / self.bin_us) as usize
    }

    pub fn retained_bytes(self) -> usize {
        let bins = self.bins_per_window().saturating_add(1);
        let cells = self.columns.saturating_mul(self.rows);
        size_of::<SignalAccumulator>()
            .saturating_add(bins.saturating_mul(size_of::<SignalBin>()))
            .saturating_add(
                bins.saturating_mul(cells)
                    .saturating_mul(size_of::<[u32; 2]>()),
            )
    }

    pub fn window_text(self) -> String {
        if self.window_us.is_multiple_of(1_000) {
            format!("{} ms", self.window_us / 1_000)
        } else {
            format!("{} µs", self.window_us)
        }
    }

    pub fn bin_text(self) -> String {
        if self.bin_us.is_multiple_of(1_000) {
            format!("{} ms", self.bin_us / 1_000)
        } else {
            format!("{} µs", self.bin_us)
        }
    }

    pub fn grid_text(self) -> String {
        format!("{}×{}", self.columns, self.rows)
    }
}

impl Default for SignalConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Moments {
    pub count: u64,
    pub sum_x: f64,
    pub sum_y: f64,
    pub sum_xx: f64,
    pub sum_yy: f64,
    pub sum_xy: f64,
}

impl Moments {
    pub fn add(&mut self, x: u16, y: u16) -> Result<(), String> {
        let x = f64::from(x);
        let y = f64::from(y);
        self.count = self
            .count
            .checked_add(1)
            .ok_or_else(|| "signal event count exceeds uint64".to_string())?;
        self.sum_x += x;
        self.sum_y += y;
        self.sum_xx += x * x;
        self.sum_yy += y * y;
        self.sum_xy += x * y;
        Ok(())
    }

    pub fn merge(&mut self, other: Self) -> Result<(), String> {
        self.count = self
            .count
            .checked_add(other.count)
            .ok_or_else(|| "signal event count exceeds uint64".to_string())?;
        self.sum_x += other.sum_x;
        self.sum_y += other.sum_y;
        self.sum_xx += other.sum_xx;
        self.sum_yy += other.sum_yy;
        self.sum_xy += other.sum_xy;
        Ok(())
    }

    pub fn centroid(self) -> Option<[f64; 2]> {
        if self.count == 0 {
            return None;
        }
        let count = self.count as f64;
        Some([self.sum_x / count, self.sum_y / count])
    }

    pub fn covariance(self) -> Option<Covariance> {
        if self.count < 2 {
            return None;
        }
        let centroid = self.centroid()?;
        let count = self.count as f64;
        let var_x = self.sum_xx / count - centroid[0] * centroid[0];
        let var_y = self.sum_yy / count - centroid[1] * centroid[1];
        let cov_xy = self.sum_xy / count - centroid[0] * centroid[1];
        if var_x + var_y <= 0.0 {
            return None;
        }
        Some(Covariance {
            var_x,
            var_y,
            cov_xy,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Covariance {
    pub var_x: f64,
    pub var_y: f64,
    pub cov_xy: f64,
}

impl Covariance {
    pub fn axis_rad(self) -> f32 {
        (0.5 * (2.0 * self.cov_xy).atan2(self.var_x - self.var_y)) as f32
    }

    pub fn anisotropy(self) -> f32 {
        let trace = self.var_x + self.var_y;
        if trace <= 0.0 {
            return 0.0;
        }
        let discriminant = ((self.var_x - self.var_y) * (self.var_x - self.var_y)
            + 4.0 * self.cov_xy * self.cov_xy)
            .max(0.0)
            .sqrt();
        (discriminant / trace).clamp(0.0, 1.0) as f32
    }

    pub fn spread(self) -> [f32; 2] {
        [
            self.var_x.max(0.0).sqrt() as f32,
            self.var_y.max(0.0).sqrt() as f32,
        ]
    }
}

#[derive(Clone, Debug)]
struct SignalBin {
    start_us: u64,
    end_us: u64,
    total: Moments,
    on: Moments,
    off: Moments,
    cells: Vec<[u32; 2]>,
}

impl SignalBin {
    fn new(start_us: u64, end_us: u64, cells: usize) -> Self {
        Self {
            start_us,
            end_us,
            total: Moments::default(),
            on: Moments::default(),
            off: Moments::default(),
            cells: vec![[0, 0]; cells],
        }
    }

    fn add(
        &mut self,
        event: NativeEvent,
        width: u32,
        height: u32,
        columns: usize,
        rows: usize,
    ) -> Result<(), String> {
        if u32::from(event.x) >= width || u32::from(event.y) >= height {
            return Err("signal event coordinate exceeds sensor geometry".into());
        }
        let column = usize::from(event.x) * columns / width as usize;
        let row = usize::from(event.y) * rows / height as usize;
        let index = row
            .checked_mul(columns)
            .and_then(|row| row.checked_add(column))
            .filter(|index| *index < self.cells.len())
            .ok_or_else(|| "signal cell index exceeds the configured grid".to_string())?;
        let polarity = usize::from(!event.on);
        self.cells[index][polarity] = self.cells[index][polarity]
            .checked_add(1)
            .ok_or_else(|| "signal cell event count exceeds uint32".to_string())?;
        self.total.add(event.x, event.y).and_then(|()| {
            if event.on {
                self.on.add(event.x, event.y)
            } else {
                self.off.add(event.x, event.y)
            }
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SignalFrame {
    pub start_us: u64,
    pub end_us: u64,
    pub window_us: u64,
    pub bin_us: u64,
    pub expected_bins: usize,
    pub observed_bins: usize,
    pub complete: bool,
    pub total_events: u64,
    pub on_events: u64,
    pub off_events: u64,
    pub total: Moments,
    pub on: Moments,
    pub off: Moments,
    pub columns: usize,
    pub rows: usize,
    pub min_total_events: u64,
    pub min_polarity_events: u64,
    pub min_cell_events: u32,
    pub cells: Vec<[u32; 2]>,
    pub balance: Option<f32>,
    pub centroid: Option<[f32; 2]>,
    pub on_centroid: Option<[f32; 2]>,
    pub off_centroid: Option<[f32; 2]>,
    pub dipole: Option<[f32; 2]>,
    pub axis_rad: Option<f32>,
    pub anisotropy: Option<f32>,
    pub spread: Option<[f32; 2]>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PolarityGradientSample {
    pub column: usize,
    pub row: usize,
    pub gx: f32,
    pub gy: f32,
    pub magnitude: f32,
    pub events: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PolarityGradient {
    pub columns: usize,
    pub rows: usize,
    pub samples: Vec<PolarityGradientSample>,
    pub mean: Option<[f32; 2]>,
    pub mean_magnitude: f32,
    pub weight: u64,
}

impl SignalFrame {
    pub fn polarity_gradient(&self) -> PolarityGradient {
        let empty = PolarityGradient {
            columns: self.columns,
            rows: self.rows,
            samples: Vec::new(),
            mean: None,
            mean_magnitude: 0.0,
            weight: 0,
        };
        if self.columns == 0 || self.rows == 0 || self.cells.len() != self.columns * self.rows {
            return empty;
        }
        let mut balance = vec![None; self.cells.len()];
        let mut counts = vec![0_u32; self.cells.len()];
        for (index, [on, off]) in self.cells.iter().enumerate() {
            let total = on.saturating_add(*off);
            counts[index] = total;
            if total >= self.min_cell_events {
                balance[index] = Some((*on as f32 - *off as f32) / total as f32);
            }
        }
        let kernel = [[1.0_f32, 2.0, 1.0], [2.0, 4.0, 2.0], [1.0, 2.0, 1.0]];
        let mut smooth = vec![None; self.cells.len()];
        for row in 0..self.rows {
            for column in 0..self.columns {
                let mut sum = 0.0_f64;
                let mut weight = 0.0_f64;
                for (dr, kernel_row) in [-1_isize, 0, 1].into_iter().zip(kernel) {
                    for (dc, kernel_weight) in [-1_isize, 0, 1].into_iter().zip(kernel_row) {
                        let neighbor_row = row as isize + dr;
                        let neighbor_column = column as isize + dc;
                        if neighbor_row < 0
                            || neighbor_column < 0
                            || neighbor_row >= self.rows as isize
                            || neighbor_column >= self.columns as isize
                        {
                            continue;
                        }
                        let index = neighbor_row as usize * self.columns + neighbor_column as usize;
                        if let Some(value) = balance[index] {
                            let cell_weight = f64::from(counts[index]) * f64::from(kernel_weight);
                            sum += f64::from(value) * cell_weight;
                            weight += cell_weight;
                        }
                    }
                }
                if weight > 0.0 {
                    smooth[column + row * self.columns] = Some((sum / weight) as f32);
                }
            }
        }
        let mut samples = Vec::new();
        let mut mean_x = 0.0_f64;
        let mut mean_y = 0.0_f64;
        let mut mean_weight = 0.0_f64;
        for row in 0..self.rows {
            for column in 0..self.columns {
                let index = row * self.columns + column;
                let Some(center) = smooth[index] else {
                    continue;
                };
                if counts[index] < self.min_cell_events {
                    continue;
                }
                let left = column.checked_sub(1).and_then(|_| smooth[index - 1]);
                let right = (column + 1 < self.columns)
                    .then(|| smooth[index + 1])
                    .flatten();
                let up = row
                    .checked_sub(1)
                    .and_then(|row| smooth[row * self.columns + column]);
                let down = (row + 1 < self.rows)
                    .then(|| smooth[(row + 1) * self.columns + column])
                    .flatten();
                let gx = match (left, right) {
                    (Some(left), Some(right)) => (right - left) / 2.0,
                    (Some(left), None) => center - left,
                    (None, Some(right)) => right - center,
                    (None, None) => 0.0,
                };
                let gy = match (up, down) {
                    (Some(up), Some(down)) => (down - up) / 2.0,
                    (Some(up), None) => center - up,
                    (None, Some(down)) => down - center,
                    (None, None) => 0.0,
                };
                let magnitude = gx.hypot(gy);
                if magnitude <= 0.0 {
                    continue;
                }
                let events = counts[index];
                samples.push(PolarityGradientSample {
                    column,
                    row,
                    gx,
                    gy,
                    magnitude,
                    events,
                });
                let weight = f64::from(events);
                mean_x += f64::from(gx) * weight;
                mean_y += f64::from(gy) * weight;
                mean_weight += weight;
            }
        }
        let mean = (mean_weight > 0.0)
            .then_some([(mean_x / mean_weight) as f32, (mean_y / mean_weight) as f32]);
        let mean_magnitude = mean.map_or(0.0, |mean| mean[0].hypot(mean[1]));
        PolarityGradient {
            columns: self.columns,
            rows: self.rows,
            samples,
            mean,
            mean_magnitude,
            weight: mean_weight as u64,
        }
    }

    pub fn angle_deg(&self) -> Option<f32> {
        self.dipole
            .map(|dipole| dipole[1].atan2(dipole[0]).to_degrees())
    }

    pub fn balance_map_rgb(&self, min_cell_events: u32, scale: usize) -> Vec<u8> {
        let max_total = self
            .cells
            .iter()
            .map(|[on, off]| on.saturating_add(*off))
            .max()
            .unwrap_or(0);
        let denominator = (max_total as f32).ln_1p();
        let scale = scale.max(1);
        let mut rgba = Vec::with_capacity(self.cells.len().saturating_mul(scale * scale * 3));
        let mut row = Vec::with_capacity(self.columns.saturating_mul(scale * 3));
        for (index, [on, off]) in self.cells.iter().enumerate() {
            let total = on.saturating_add(*off);
            let pixel = if total < min_cell_events || denominator <= 0.0 {
                [0, 0, 0]
            } else {
                let activity = (total as f32).ln_1p() / denominator;
                let balance = (*on as f32 - *off as f32) / total as f32;
                let color = if balance >= 0.0 {
                    [255.0, 80.0, 200.0]
                } else {
                    [0.0, 210.0, 220.0]
                };
                let intensity = activity * balance.abs().clamp(0.12, 1.0);
                color.map(|channel| (channel * intensity).clamp(0.0, 255.0) as u8)
            };
            for _ in 0..scale {
                row.extend_from_slice(&pixel);
            }
            if (index + 1) % self.columns.max(1) == 0 {
                for _ in 0..scale {
                    rgba.extend_from_slice(&row);
                }
                row.clear();
            }
        }
        rgba
    }
}

#[derive(Clone, Debug)]
pub struct SignalAccumulator {
    config: SignalConfig,
    width: u32,
    height: u32,
    closed: VecDeque<SignalBin>,
    open: Option<SignalBin>,
    last_event_us: Option<u64>,
    last_advance_us: Option<u64>,
}

impl SignalAccumulator {
    pub fn new(width: u32, height: u32, config: SignalConfig) -> Result<Self, String> {
        let config = config.validate()?;
        if width == 0 || height == 0 {
            return Err("signal geometry must be nonempty".into());
        }
        Ok(Self {
            config,
            width,
            height,
            closed: VecDeque::with_capacity(config.bins_per_window()),
            open: None,
            last_event_us: None,
            last_advance_us: None,
        })
    }

    pub fn config(&self) -> SignalConfig {
        self.config
    }

    pub fn observe(&mut self, event: NativeEvent) -> Result<(), String> {
        if u32::from(event.x) >= self.width || u32::from(event.y) >= self.height {
            return Err("signal event coordinate exceeds sensor geometry".into());
        }
        if self
            .last_event_us
            .is_some_and(|previous| event.t_us < previous)
        {
            return Err("signal event timestamps regress".into());
        }
        let bin_start = event.t_us - event.t_us % self.config.bin_us;
        if self
            .open
            .as_ref()
            .is_none_or(|open| open.start_us != bin_start)
        {
            self.advance_to(event.t_us)?;
        }
        let cells = self
            .config
            .columns
            .checked_mul(self.config.rows)
            .ok_or_else(|| "signal grid cell count overflows usize".to_string())?;
        let open = self.open.get_or_insert_with(|| {
            SignalBin::new(bin_start, bin_start + self.config.bin_us, cells)
        });
        open.add(
            event,
            self.width,
            self.height,
            self.config.columns,
            self.config.rows,
        )?;
        self.last_event_us = Some(event.t_us);
        Ok(())
    }

    pub fn advance_to(&mut self, now_us: u64) -> Result<(), String> {
        if self
            .last_advance_us
            .is_some_and(|previous| now_us < previous)
        {
            return Err("signal clock regressed".into());
        }
        self.last_advance_us = Some(now_us);
        let cells = self
            .config
            .columns
            .checked_mul(self.config.rows)
            .ok_or_else(|| "signal grid cell count overflows usize".to_string())?;
        let bin_start = now_us - now_us % self.config.bin_us;
        if self.open.is_none() {
            self.open = Some(SignalBin::new(
                bin_start,
                bin_start.saturating_add(self.config.bin_us),
                cells,
            ));
        }
        let gap_limit = self
            .config
            .window_us
            .saturating_add(self.config.bin_us.saturating_mul(2));
        if self
            .open
            .as_ref()
            .is_some_and(|open| now_us.saturating_sub(open.start_us) > gap_limit)
        {
            self.closed.clear();
            self.open = Some(SignalBin::new(
                bin_start,
                bin_start.saturating_add(self.config.bin_us),
                cells,
            ));
            return Ok(());
        }
        while self.open.as_ref().is_some_and(|open| open.end_us <= now_us) {
            let end_us = self.open.as_ref().expect("open bin exists").end_us;
            let open = self.open.take().expect("open bin exists");
            self.closed.push_back(open);
            let next_start = end_us;
            self.open = Some(SignalBin::new(
                next_start,
                next_start.saturating_add(self.config.bin_us),
                cells,
            ));
            if next_start >= now_us {
                break;
            }
        }
        let expected = self.config.bins_per_window();
        while self.closed.len() > expected {
            self.closed.pop_front();
        }
        Ok(())
    }

    pub fn frame_at(&mut self, now_us: u64) -> Result<SignalFrame, String> {
        self.advance_to(now_us)?;
        let bin_us = self.config.bin_us;
        let end_us = now_us - now_us % bin_us;
        let start_us = end_us.saturating_sub(self.config.window_us);
        let expected = self.config.bins_per_window();
        let cells = self
            .config
            .columns
            .checked_mul(self.config.rows)
            .ok_or_else(|| "signal grid cell count overflows usize".to_string())?;
        let mut total = Moments::default();
        let mut on = Moments::default();
        let mut off = Moments::default();
        let mut map = vec![[0_u32; 2]; cells];
        let mut observed_bins = 0_usize;
        for index in 0..expected {
            let expected_start = start_us.saturating_add(index as u64 * bin_us);
            let expected_end = expected_start.saturating_add(bin_us);
            let Some(bin) = self
                .closed
                .iter()
                .find(|bin| bin.start_us == expected_start && bin.end_us == expected_end)
            else {
                continue;
            };
            observed_bins += 1;
            total.merge(bin.total)?;
            on.merge(bin.on)?;
            off.merge(bin.off)?;
            for (destination, source) in map.iter_mut().zip(bin.cells.iter()) {
                destination[0] = destination[0]
                    .checked_add(source[0])
                    .ok_or_else(|| "signal map ON count exceeds uint32".to_string())?;
                destination[1] = destination[1]
                    .checked_add(source[1])
                    .ok_or_else(|| "signal map OFF count exceeds uint32".to_string())?;
            }
        }
        let complete = observed_bins == expected;
        let total_events = total.count;
        let on_events = on.count;
        let off_events = off.count;
        let balance = if complete && total_events > 0 {
            Some(((on_events as f64 - off_events as f64) / total_events as f64) as f32)
        } else {
            None
        };
        let centroid = if complete {
            total
                .centroid()
                .map(|point| [point[0] as f32, point[1] as f32])
        } else {
            None
        };
        let on_centroid = if complete && on_events >= self.config.min_polarity_events {
            on.centroid()
                .map(|point| [point[0] as f32, point[1] as f32])
        } else {
            None
        };
        let off_centroid = if complete && off_events >= self.config.min_polarity_events {
            off.centroid()
                .map(|point| [point[0] as f32, point[1] as f32])
        } else {
            None
        };
        let dipole = match (on_centroid, off_centroid) {
            (Some(on), Some(off)) if total_events >= self.config.min_total_events => {
                Some([on[0] - off[0], on[1] - off[1]])
            }
            _ => None,
        };
        let covariance = if complete && total_events >= self.config.min_total_events {
            total.covariance()
        } else {
            None
        };
        let axis_rad = covariance
            .filter(|covariance| covariance.anisotropy() >= SIGNAL_MIN_AXIS_ANISOTROPY)
            .map(Covariance::axis_rad);
        let anisotropy = covariance.map(Covariance::anisotropy);
        let spread = covariance.map(Covariance::spread);
        Ok(SignalFrame {
            start_us,
            end_us,
            window_us: self.config.window_us,
            bin_us: self.config.bin_us,
            expected_bins: expected,
            observed_bins,
            complete,
            total_events,
            on_events,
            off_events,
            total,
            on,
            off,
            columns: self.config.columns,
            rows: self.config.rows,
            min_total_events: self.config.min_total_events,
            min_polarity_events: self.config.min_polarity_events,
            min_cell_events: self.config.min_cell_events,
            cells: map,
            balance,
            centroid,
            on_centroid,
            off_centroid,
            dipole,
            axis_rad,
            anisotropy,
            spread,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(t_us: u64, x: u16, y: u16, on: bool) -> NativeEvent {
        NativeEvent { t_us, x, y, on }
    }

    fn filled_accumulator() -> SignalAccumulator {
        let mut accumulator = SignalAccumulator::new(1280, 720, SignalConfig::default()).unwrap();
        for index in 0..100_u16 {
            let offset = f32::from(index) * 4.0;
            accumulator
                .observe(event(
                    1_000_000 + u64::from(index) * 1_000,
                    100 + offset as u16,
                    200,
                    index % 2 == 0,
                ))
                .unwrap();
        }
        for index in 0..100_u16 {
            let offset = f32::from(index) * 4.0;
            accumulator
                .observe(event(
                    1_100_000 + u64::from(index) * 1_000,
                    300 + offset as u16,
                    400,
                    index % 2 == 0,
                ))
                .unwrap();
        }
        accumulator
    }

    #[test]
    fn moments_have_expected_centroid_covariance_and_spread() {
        let mut moments = Moments::default();
        for (x, y) in [(10, 20), (30, 40), (10, 40), (30, 20)] {
            moments.add(x, y).unwrap();
        }
        assert_eq!(moments.count, 4);
        assert_eq!(moments.centroid(), Some([20.0, 30.0]));
        let covariance = moments.covariance().unwrap();
        assert!((covariance.var_x - 100.0).abs() < 1e-9);
        assert!((covariance.var_y - 100.0).abs() < 1e-9);
        assert!((covariance.cov_xy - 0.0).abs() < 1e-9);
        assert!(covariance.anisotropy().abs() < 1e-5);
        assert_eq!(covariance.spread(), [10.0, 10.0]);
    }

    #[test]
    fn anisotropic_cloud_reports_major_axis_and_anisotropy() {
        let mut moments = Moments::default();
        for x in 0..100 {
            moments.add(x, 0).unwrap();
        }
        let covariance = moments.covariance().unwrap();
        assert!(covariance.axis_rad().abs() < 1e-5);
        assert!(covariance.anisotropy() > 0.99);
        assert!(covariance.spread()[0] > covariance.spread()[1]);
    }

    #[test]
    fn dipole_points_from_off_centroid_to_on_centroid() {
        let mut accumulator = SignalAccumulator::new(200, 200, SignalConfig::default()).unwrap();
        for index in 0..150_u16 {
            accumulator
                .observe(event(1_000_000 + u64::from(index) * 100, 100, 100, true))
                .unwrap();
        }
        for index in 0..50_u16 {
            accumulator
                .observe(event(1_015_000 + u64::from(index) * 100, 40, 100, false))
                .unwrap();
        }
        let frame = accumulator.frame_at(1_100_000).unwrap();
        assert!(frame.complete);
        assert_eq!(frame.observed_bins, frame.expected_bins);
        assert!(frame.dipole.unwrap()[0] > 59.0);
        assert!(frame.dipole.unwrap()[1].abs() < 1e-3);
        assert!(frame.angle_deg().unwrap().abs() < 1e-3);
        assert!(frame.balance.unwrap() > 0.0);
    }

    #[test]
    fn incomplete_window_does_not_publish_direction() {
        let mut accumulator = SignalAccumulator::new(200, 200, SignalConfig::default()).unwrap();
        for index in 0..10_u16 {
            accumulator
                .observe(event(1_000_000 + u64::from(index) * 1_000, 100, 100, true))
                .unwrap();
        }
        let frame = accumulator.frame_at(1_020_000).unwrap();
        assert!(!frame.complete);
        assert!(frame.observed_bins < frame.expected_bins);
        assert!(frame.dipole.is_none());
        assert!(frame.centroid.is_none());
        assert!(frame.balance.is_none());
    }

    #[test]
    fn empty_window_is_complete_without_direction() {
        let mut accumulator = SignalAccumulator::new(200, 200, SignalConfig::default()).unwrap();
        accumulator.advance_to(1_000_000).unwrap();
        let frame = accumulator.frame_at(1_100_000).unwrap();
        assert!(frame.complete);
        assert_eq!(frame.total_events, 0);
        assert!(frame.dipole.is_none());
        assert!(frame.axis_rad.is_none());
    }

    #[test]
    fn long_gap_resets_retained_bins_and_marks_window_incomplete() {
        let mut accumulator = SignalAccumulator::new(200, 200, SignalConfig::default()).unwrap();
        accumulator
            .observe(event(1_000_000, 100, 100, true))
            .unwrap();
        accumulator
            .observe(event(5_000_000, 100, 100, false))
            .unwrap();
        let frame = accumulator.frame_at(5_050_000).unwrap();
        assert!(!frame.complete);
        assert!(frame.observed_bins < frame.expected_bins);
        assert!(accumulator.closed.len() <= accumulator.config().bins_per_window());
    }

    #[test]
    fn timestamp_regression_is_rejected() {
        let mut accumulator = SignalAccumulator::new(200, 200, SignalConfig::default()).unwrap();
        accumulator.observe(event(2_000_000, 1, 1, true)).unwrap();
        assert!(accumulator.observe(event(1_000_000, 1, 1, true)).is_err());
    }

    #[test]
    fn out_of_geometry_event_is_rejected() {
        let mut accumulator = SignalAccumulator::new(200, 200, SignalConfig::default()).unwrap();
        assert!(accumulator.observe(event(2_000_000, 200, 1, true)).is_err());
    }

    fn gradient_frame(
        columns: usize,
        rows: usize,
        balance: impl Fn(usize, usize) -> i8,
    ) -> SignalFrame {
        let config = SignalConfig {
            columns,
            rows,
            min_cell_events: 8,
            min_total_events: 16,
            min_polarity_events: 4,
            ..SignalConfig::default()
        };
        let mut accumulator =
            SignalAccumulator::new((columns * 4) as u32, (rows * 4) as u32, config).unwrap();
        let mut time_us = 1_000_000_u64;
        for row in 0..rows {
            for column in 0..columns {
                let value = balance(column, row);
                for index in 0..8_u8 {
                    let on = match value {
                        1 => true,
                        -1 => false,
                        _ => index.is_multiple_of(2),
                    };
                    accumulator
                        .observe(NativeEvent {
                            t_us: time_us,
                            x: (column * 4 + 2) as u16,
                            y: (row * 4 + 2) as u16,
                            on,
                        })
                        .unwrap();
                    time_us += 1;
                }
            }
        }
        accumulator.frame_at(1_100_000).unwrap()
    }

    #[test]
    fn lateral_balance_step_has_a_rightward_mean_gradient() {
        let frame = gradient_frame(32, 18, |column, _| if column < 16 { -1 } else { 1 });
        let gradient = frame.polarity_gradient();
        assert!(!gradient.samples.is_empty());
        let mean = gradient.mean.unwrap();
        assert!(mean[0] > 0.01, "mean gradient x was {}", mean[0]);
        assert!(mean[1].abs() < 0.01, "mean gradient y was {}", mean[1]);
        assert!(gradient.mean_magnitude > 0.01);
    }

    #[test]
    fn radial_balance_pattern_has_low_mean_gradient_and_diverse_samples() {
        let frame = gradient_frame(32, 18, |column, row| {
            let dx = column as f32 - 15.5;
            let dy = row as f32 - 8.5;
            let distance = dx.hypot(dy);
            if distance < 4.0 {
                1
            } else if distance < 8.0 {
                -1
            } else {
                0
            }
        });
        let gradient = frame.polarity_gradient();
        assert!(!gradient.samples.is_empty());
        let mean_abs = gradient
            .samples
            .iter()
            .map(|sample| sample.magnitude)
            .sum::<f32>()
            / gradient.samples.len() as f32;
        assert!(
            gradient.mean_magnitude < mean_abs * 0.5,
            "radial mean {} was not small against sample mean {mean_abs}",
            gradient.mean_magnitude
        );
        assert!(gradient.samples.iter().any(|sample| sample.gx > 0.01));
        assert!(gradient.samples.iter().any(|sample| sample.gx < -0.01));
        assert!(gradient.samples.iter().any(|sample| sample.gy > 0.01));
        assert!(gradient.samples.iter().any(|sample| sample.gy < -0.01));
    }

    #[test]
    fn low_count_cells_are_excluded_from_the_gradient_field() {
        let mut frame = gradient_frame(32, 18, |column, _| if column < 16 { -1 } else { 1 });
        frame.cells[5] = [0, 1];
        let gradient = frame.polarity_gradient();
        assert!(
            gradient
                .samples
                .iter()
                .all(|sample| sample.column + sample.row * gradient.columns != 5)
        );
    }

    #[test]
    fn balanced_cells_have_no_polarity_gradient() {
        let frame = gradient_frame(32, 18, |_, _| 0);
        let gradient = frame.polarity_gradient();
        assert!(gradient.samples.is_empty());
        assert!(gradient.mean.is_none());
    }

    #[test]
    fn balance_map_marks_low_count_cells_unavailable() {
        let mut frame = filled_accumulator().frame_at(1_200_000).unwrap();
        frame.cells[0] = [1, 0];
        let rgb = frame.balance_map_rgb(16, 1);
        assert_eq!(&rgb[..3], &[0, 0, 0]);
    }

    fn configured_frame(config: SignalConfig, duration_us: u64) -> SignalFrame {
        let mut accumulator = SignalAccumulator::new(128, 128, config).unwrap();
        let mut time_us = 1_000_000_u64;
        let end_us = time_us + duration_us;
        while time_us < end_us {
            accumulator
                .observe(event(time_us, 64, 64, time_us.is_multiple_of(2)))
                .unwrap();
            time_us += 1_000;
        }
        accumulator.frame_at(end_us).unwrap()
    }

    #[test]
    fn explicit_configurations_publish_their_window_bin_and_grid() {
        let short = SignalConfig::new(100_000, 10_000, 32, 18);
        let long = SignalConfig::new(200_000, 25_000, 16, 9);
        assert_eq!(short.bins_per_window(), 10);
        assert_eq!(long.bins_per_window(), 8);

        let short_frame = configured_frame(short, 100_000);
        assert!(short_frame.complete);
        assert_eq!(short_frame.window_us, 100_000);
        assert_eq!(short_frame.bin_us, 10_000);
        assert_eq!(short_frame.expected_bins, 10);
        assert_eq!((short_frame.columns, short_frame.rows), (32, 18));
        assert_eq!(short_frame.cells.len(), 32 * 18);

        let long_frame = configured_frame(long, 200_000);
        assert!(long_frame.complete);
        assert_eq!(long_frame.window_us, 200_000);
        assert_eq!(long_frame.bin_us, 25_000);
        assert_eq!(long_frame.expected_bins, 8);
        assert_eq!((long_frame.columns, long_frame.rows), (16, 9));
        assert_eq!(long_frame.cells.len(), 16 * 9);

        assert_eq!(short.window_text(), "100 ms");
        assert_eq!(long.window_text(), "200 ms");
        assert_eq!(long.bin_text(), "25 ms");
        assert_eq!(long.grid_text(), "16×9");
    }

    #[test]
    fn custom_window_stays_incomplete_until_every_bin_is_observed() {
        let config = SignalConfig::new(40_000, 10_000, 8, 4);
        let mut accumulator = SignalAccumulator::new(80, 80, config).unwrap();
        for index in 0..30_u16 {
            accumulator
                .observe(event(1_000_000 + u64::from(index) * 1_000, 40, 40, true))
                .unwrap();
        }
        let incomplete = accumulator.frame_at(1_030_000).unwrap();
        assert_eq!(incomplete.expected_bins, 4);
        assert_eq!(incomplete.observed_bins, 3);
        assert!(!incomplete.complete);
        assert!(incomplete.balance.is_none());
        assert!(incomplete.centroid.is_none());
        assert!(incomplete.dipole.is_none());
        assert_eq!(incomplete.window_us, 40_000);

        for index in 30..40_u16 {
            accumulator
                .observe(event(1_000_000 + u64::from(index) * 1_000, 40, 40, true))
                .unwrap();
        }
        let complete = accumulator.frame_at(1_040_000).unwrap();
        assert_eq!(complete.observed_bins, 4);
        assert!(complete.complete);
        assert!(complete.balance.is_some());
    }

    #[test]
    fn oversized_signal_configuration_is_rejected_before_allocation() {
        let oversized = SignalConfig {
            window_us: 1_024_000,
            bin_us: 1_000,
            columns: 128,
            rows: 128,
            ..SignalConfig::DEFAULT
        };
        assert!(oversized.validate().unwrap_err().contains("would retain"));
        assert!(SignalAccumulator::new(128, 128, oversized).is_err());
        assert!(
            SignalConfig {
                window_us: 100_000,
                bin_us: 30_000,
                ..SignalConfig::DEFAULT
            }
            .validate()
            .unwrap_err()
            .contains("whole number")
        );
    }
}
