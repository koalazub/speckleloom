use std::time::Duration;

use native_stream_types::{SensorGeometry, SensorGeometryBounds, SensorGeometryError};
use rerun::{Color, Image, RecordingStream, Scalars, SeriesLines, TextLog, datatypes::ColorModel};

use super::super::{DeviceGeometry, NativeEvent};
use super::{DisplayCoverage, SENSOR_MICROSECONDS, SENSOR_TIMELINE};

pub(super) const WINDOW_US: u64 = 50_000;
const MAX_WIDTH: u32 = 160;
const MAX_HEIGHT: u32 = 90;

struct SpatialCells {
    geometry: SensorGeometry,
    cell_size: u32,
    width: u32,
    height: u32,
    on: Vec<u32>,
    off: Vec<u32>,
    last_us: Vec<Option<u64>>,
}

impl SpatialCells {
    fn new(geometry: DeviceGeometry) -> Result<Self, String> {
        let sensor = SensorGeometry::new_bounded(
            geometry.width,
            geometry.height,
            SensorGeometryBounds::new(u32::MAX, u64::MAX),
        )
        .map_err(|error| match error {
            SensorGeometryError::ZeroDimension { .. } => {
                "Recorded sensor geometry is empty.".into()
            }
            other => format!("Recorded sensor geometry is invalid: {other}"),
        })?;
        let cell_size = sensor
            .width()
            .div_ceil(MAX_WIDTH)
            .max(sensor.height().div_ceil(MAX_HEIGHT))
            .max(1);
        let width = sensor.width().div_ceil(cell_size);
        let height = sensor.height().div_ceil(cell_size);
        let cells = (width * height) as usize;
        Ok(Self {
            geometry: sensor,
            cell_size,
            width,
            height,
            on: vec![0; cells],
            off: vec![0; cells],
            last_us: vec![None; cells],
        })
    }

    fn receive(&mut self, event: NativeEvent) -> Result<(), String> {
        if !self.geometry.contains(event.x, event.y) {
            return Err("Event coordinates exceed the recorded sensor geometry.".into());
        }
        let index = (u32::from(event.y) / self.cell_size * self.width
            + u32::from(event.x) / self.cell_size) as usize;
        let counts = if event.on {
            &mut self.on
        } else {
            &mut self.off
        };
        let count = counts
            .get_mut(index)
            .ok_or_else(|| "Event coordinates exceed the recorded display cells.".to_owned())?;
        *count = count.checked_add(1).ok_or_else(|| {
            "Display-cell event count overflowed; inspection is incomplete.".to_owned()
        })?;
        let last_us = self
            .last_us
            .get_mut(index)
            .ok_or_else(|| "Event coordinates exceed the recorded display cells.".to_owned())?;
        *last_us = Some(event.t_us);
        Ok(())
    }

    fn reset_counts(&mut self) {
        self.on.fill(0);
        self.off.fill(0);
    }

    fn log(&self, rec: &RecordingStream, time_us: u64) -> Result<(), String> {
        let maximum = self
            .on
            .iter()
            .zip(&self.off)
            .map(|(on, off)| on.saturating_add(*off))
            .max()
            .unwrap_or(0);
        let denominator = (maximum as f32).ln_1p();
        let activity = self
            .on
            .iter()
            .zip(&self.off)
            .map(|(on, off)| {
                let total = on.saturating_add(*off) as f32;
                if denominator <= 0.0 {
                    0
                } else {
                    (total.ln_1p() / denominator * 255.0).round() as u8
                }
            })
            .collect::<Vec<_>>();
        let age = self
            .last_us
            .iter()
            .map(|last| {
                last.map_or(f32::NAN, |last| {
                    time_us.saturating_sub(last) as f32 / 1000.0
                })
            })
            .collect::<Vec<_>>();
        let resolution = [self.width, self.height];
        for (path, image) in [
            (
                "events/inspection/activity",
                Image::from_elements(&activity, resolution, ColorModel::L),
            ),
            (
                "events/inspection/age_ms",
                Image::from_elements(&age, resolution, ColorModel::L),
            ),
            (
                "events/inspection/on",
                Image::from_elements(&self.on, resolution, ColorModel::L),
            ),
            (
                "events/inspection/off",
                Image::from_elements(&self.off, resolution, ColorModel::L),
            ),
        ] {
            rec.log(path, &image)
                .map_err(|error| format!("Cannot log inspection image: {error}"))?;
        }
        Ok(())
    }
}

pub(super) struct DescriptiveViews {
    coverage: DisplayCoverage,
    cells: Option<SpatialCells>,
    first_us: Option<u64>,
    last_us: Option<u64>,
    start_us: Option<u64>,
    next_image_us: Option<u64>,
    image_interval_us: u64,
    on: u64,
    off: u64,
}

impl DescriptiveViews {
    pub(super) fn new(coverage: DisplayCoverage, image_interval_us: u64) -> Self {
        Self {
            coverage,
            cells: None,
            first_us: None,
            last_us: None,
            start_us: None,
            next_image_us: None,
            image_interval_us,
            on: 0,
            off: 0,
        }
    }

    pub(super) fn configure(rec: &RecordingStream) -> Result<(), String> {
        for (name, color) in [
            ("total", Color::from_rgb(160, 160, 170)),
            ("on", Color::from_rgb(255, 165, 0)),
            ("off", Color::from_rgb(0, 220, 230)),
        ] {
            for group in ["counts", "rates"] {
                rec.log_static(
                    format!("events/inspection/{group}/{name}"),
                    &SeriesLines::new().with_colors([color]).with_names([name]),
                )
                .map_err(|error| format!("Cannot configure inspection series: {error}"))?;
            }
        }
        rec.log_static("recording/display", &TextLog::new("Descriptive display, not inferred mechanics. Counts include every decoded event in the selected coverage, independent of point sampling. Maps aggregate sensor pixels into bounded cells and preserve numeric counts. Age is milliseconds since the last observed event in each cell; unseen cells are unavailable. Sensor-aligned 50 ms bins publish exact counts and rates only after their complete interval has been decoded; initial and final partial bins have counts but no rate. Spatial inspection images accumulate cell counts and update at a bounded cadence across the selected interval, so long recordings keep a bounded number of image frames; the final image includes the last partial frame. Raw point trails span 50 ms. Source integrity remains provisional until the importer finishes. Eyes and interpretation remain the operator's."))
            .map_err(|error| format!("Cannot describe inspection display: {error}"))?;
        Ok(())
    }

    pub(super) fn receive(
        &mut self,
        rec: &RecordingStream,
        event: NativeEvent,
        geometry: Option<DeviceGeometry>,
    ) -> Result<(), String> {
        if !self.coverage.contains(event.t_us) {
            return Ok(());
        }
        let first = self.first_us.is_none();
        let start_us = event.t_us / WINDOW_US * WINDOW_US;
        if let Some(previous_start) = self.start_us
            && start_us != previous_start
        {
            let end_us = previous_start
                .checked_add(WINDOW_US)
                .ok_or_else(|| "Display window exceeds sensor-time bounds.".to_owned())?;
            let logged = self.publish(rec, end_us - 1, true)?;
            self.reset_counts();
            if logged && let Some(cells) = &mut self.cells {
                cells.reset_counts();
            }
            if start_us > end_us {
                self.start_us = Some(end_us);
                self.publish(rec, end_us + WINDOW_US - 1, true)?;
            }
        }
        self.start_us = Some(start_us);
        self.first_us.get_or_insert(event.t_us);
        self.last_us = Some(event.t_us);
        if self.cells.is_none()
            && let Some(geometry) = geometry
        {
            let cells = SpatialCells::new(geometry)?;
            rec.log_static("recording/spatial_cells", &TextLog::new(format!("Sensor {} × {} px. Map {} × {} cells; each cell spans up to {} × {} sensor pixels. Values are events per cell, not intensity or force. Recency includes observed events only; unknown cells are not zero.", geometry.width, geometry.height, cells.width, cells.height, cells.cell_size, cells.cell_size)))
                .map_err(|error| format!("Cannot describe spatial cells: {error}"))?;
            self.cells = Some(cells);
        }
        if let Some(cells) = &mut self.cells {
            cells.receive(event)?;
        }
        if event.on {
            self.on += 1;
        } else {
            self.off += 1;
        }
        if first {
            self.publish(rec, event.t_us, false)?;
        }
        Ok(())
    }

    fn reset_counts(&mut self) {
        self.on = 0;
        self.off = 0;
    }

    fn publish(
        &mut self,
        rec: &RecordingStream,
        time_us: u64,
        closed: bool,
    ) -> Result<bool, String> {
        let micros = match i64::try_from(time_us) {
            Ok(micros) => micros,
            Err(error) => {
                return Err(format!(
                    "Display time exceeds the integer timeline: {error}"
                ));
            }
        };
        micros
            .checked_mul(1000)
            .ok_or_else(|| "Display time exceeds the duration timeline.".to_owned())?;
        rec.set_time_sequence(SENSOR_MICROSECONDS, micros);
        rec.set_time(SENSOR_TIMELINE, Duration::from_micros(time_us));
        let start_us = self.start_us.unwrap_or(time_us);
        let complete = closed
            && self.first_us.is_some_and(|first| first <= start_us)
            && start_us >= self.coverage.start_us
            && u128::from(start_us) + u128::from(WINDOW_US) <= self.coverage.end_us_exclusive;
        for (name, count) in [
            ("total", self.on + self.off),
            ("on", self.on),
            ("off", self.off),
        ] {
            rec.log(
                format!("events/inspection/counts/{name}"),
                &Scalars::new([count as f64]),
            )
            .map_err(|error| format!("Cannot log inspection counts: {error}"))?;
            let rate = if complete {
                Scalars::new([count as f64 * 1_000_000.0 / WINDOW_US as f64])
            } else {
                Scalars::clear_fields()
            };
            rec.log(format!("events/inspection/rates/{name}"), &rate)
                .map_err(|error| format!("Cannot log inspection rates: {error}"))?;
        }
        let total = self.on + self.off;
        let balance = if total > 0 {
            Scalars::new([(self.on as f64 - self.off as f64) / total as f64])
        } else {
            Scalars::clear_fields()
        };
        for (path, values) in [
            ("events/inspection/polarity_balance", balance),
            (
                "events/inspection/window_complete",
                Scalars::new([if complete { 1.0 } else { 0.0 }]),
            ),
            (
                "events/inspection/window_start_us",
                Scalars::new([start_us as f64]),
            ),
        ] {
            rec.log(path, &values)
                .map_err(|error| format!("Cannot log inspection window: {error}"))?;
        }
        let mut logged = false;
        if let Some(cells) = &mut self.cells {
            let due = self.image_interval_us == WINDOW_US
                || self
                    .next_image_us
                    .is_none_or(|next| start_us >= next || !closed);
            if due {
                cells.log(rec, time_us)?;
                self.next_image_us = start_us.checked_add(self.image_interval_us);
                logged = true;
            }
        }
        Ok(logged)
    }

    pub(super) fn finish(&mut self, rec: &RecordingStream) -> Result<(), String> {
        if let Some(last_us) = self.last_us {
            self.publish(rec, last_us, false)?;
        } else {
            rec.log_static("recording/observations", &TextLog::new("No events in the displayed interval. Activity, recency and rates are unavailable; recorded trigger edges remain separate."))
                .map_err(|error| format!("Cannot report empty inspection: {error}"))?;
        }
        if self.cells.is_none() && self.last_us.is_some() {
            rec.log_static("recording/spatial_cells", &TextLog::new("Sensor geometry unavailable. Spatial maps are unavailable; raw coordinates and temporal counts remain inspectable."))
                .map_err(|error| format!("Cannot report unavailable geometry: {error}"))?;
        }
        Ok(())
    }
}
