use std::collections::BTreeMap;

use native_stream_types::NativeEvent;
use rerun::{
    Color, Image, LineStrips3D, Points3D, RecordingStream, Tensor, TextLog, Transform3D,
    VoxelGridMap,
    datatypes::{TensorBuffer, TensorData},
};

use super::EventVisualizer;
use super::plan::{
    ESTIMATED_POINT_BYTES, ESTIMATED_VOXEL_BYTES, MAX_EVENT_FRAMES, MAX_MAP_FRAMES,
    MAX_SURFACE_FRAMES, MAX_VOXEL_FRAMES, MAX_VOXELS_PER_FRAME, TRIGGER_MONTAGE_GAP_PIXELS,
};

pub(super) struct TriggerWindow {
    pub(super) sequence: usize,
    pub(super) trigger_us: u64,
    pub(super) id: u8,
    pub(super) seen: u64,
    pub(super) ordinal: u64,
    pub(super) samples: BTreeMap<(u64, u64), NativeEvent>,
}

impl TriggerWindow {
    pub(super) fn new(sequence: usize, trigger_us: u64, id: u8) -> Self {
        Self {
            sequence,
            trigger_us,
            id,
            seen: 0,
            ordinal: 0,
            samples: BTreeMap::new(),
        }
    }

    pub(super) fn push(&mut self, event: NativeEvent, limit: usize) {
        self.seen = self.seen.saturating_add(1);
        let ordinal = self.ordinal;
        self.ordinal = self.ordinal.saturating_add(1);
        let key = (sample_priority(event, ordinal), ordinal);
        if self.samples.len() < limit {
            self.samples.insert(key, event);
        } else if let Some(last) = self.samples.last_key_value().map(|(last, _)| *last)
            && key < last
        {
            self.samples.remove(&last);
            self.samples.insert(key, event);
        }
    }
}

impl EventVisualizer {
    pub(super) fn log_event_frames(
        &mut self,
        rec: &RecordingStream,
        frame_start_us: u64,
        boundary_us: u64,
        terminal: bool,
    ) -> Result<(), String> {
        if self.frames_logged >= MAX_EVENT_FRAMES {
            return Ok(());
        }
        let on_count = self.frame_on_count();
        let off_count = self.frame_off_count();
        if on_count == 0 && off_count == 0 {
            return Ok(());
        }
        let pixels = self.on_counts.len();
        let on_max = self.on_counts.iter().copied().max().unwrap_or(0);
        let off_max = self.off_counts.iter().copied().max().unwrap_or(0);
        let mut on_image = Vec::with_capacity(pixels);
        let mut off_image = Vec::with_capacity(pixels);
        let mut polarity_image = Vec::with_capacity(pixels.saturating_mul(3));
        for (&on_count, &off_count) in self.on_counts.iter().zip(self.off_counts.iter()) {
            let on = log_scaled(on_count, on_max);
            let off = log_scaled(off_count, off_max);
            on_image.push(on);
            off_image.push(off);
            let red = on;
            let green = ((u32::from(on) * 165 + u32::from(off) * 220) / 255) as u8;
            let blue = off;
            polarity_image.extend_from_slice(&[red, green, blue]);
        }
        let resolution = [self.geometry.width, self.geometry.height];
        rec.log(
            "events/frames/on",
            &Image::from_elements(&on_image, resolution, rerun::datatypes::ColorModel::L),
        )
        .map_err(|error| format!("cannot log ON event frame: {error}"))?;
        rec.log(
            "events/frames/off",
            &Image::from_elements(&off_image, resolution, rerun::datatypes::ColorModel::L),
        )
        .map_err(|error| format!("cannot log OFF event frame: {error}"))?;
        rec.log(
            "events/frames/polarity",
            &Image::from_rgb24(polarity_image, resolution),
        )
        .map_err(|error| format!("cannot log polarity event frame: {error}"))?;
        self.frames_logged = self.frames_logged.saturating_add(1);
        let charge = u64::try_from(pixels).unwrap_or(u64::MAX).saturating_mul(5);
        let state = if terminal {
            "terminal partial interval"
        } else {
            "interval"
        };
        rec.log(
            "events/frames",
            &TextLog::new(format!(
                "frame={} {state} start_us={} end_us={} interval_us={} ON={} OFF={} total={} max_on_cell={} max_off_cell={} image={}×{} full_resolution=true intensity=log1p ON=orange OFF=cyan estimated_bytes={}",
                self.frames_logged,
                frame_start_us,
                boundary_us,
                boundary_us.saturating_sub(frame_start_us),
                on_count,
                off_count,
                on_count.saturating_add(off_count),
                on_max,
                off_max,
                self.geometry.width,
                self.geometry.height,
                charge
            )),
        )
        .map_err(|error| format!("cannot log event frame status: {error}"))?;
        self.charge(charge, "event frame")
    }

    pub(super) fn log_surface(
        &mut self,
        rec: &RecordingStream,
        sample_us: u64,
        terminal: bool,
    ) -> Result<(), String> {
        if self.surface_frames_logged >= MAX_SURFACE_FRAMES {
            return Ok(());
        }
        let pixels = self.on_counts.len();
        let tau = self.plan.surface_tau_us.max(1) as f32;
        let mut on_image = Vec::with_capacity(pixels);
        let mut off_image = Vec::with_capacity(pixels);
        let mut combined = Vec::with_capacity(pixels.saturating_mul(3));
        let mut active_on = 0_u64;
        let mut active_off = 0_u64;
        for (&last_on, &last_off) in self.last_on_us.iter().zip(self.last_off_us.iter()) {
            let on = surface_value(sample_us, last_on, tau);
            let off = surface_value(sample_us, last_off, tau);
            if last_on != u64::MAX {
                active_on = active_on.saturating_add(1);
            }
            if last_off != u64::MAX {
                active_off = active_off.saturating_add(1);
            }
            on_image.push(on);
            off_image.push(off);
            combined.extend_from_slice(&[
                on,
                ((u32::from(on) * 165 + u32::from(off) * 220) / 255) as u8,
                off,
            ]);
        }
        let resolution = [self.geometry.width, self.geometry.height];
        rec.log(
            "events/surface/on",
            &Image::from_elements(&on_image, resolution, rerun::datatypes::ColorModel::L),
        )
        .map_err(|error| format!("cannot log ON time surface: {error}"))?;
        rec.log(
            "events/surface/off",
            &Image::from_elements(&off_image, resolution, rerun::datatypes::ColorModel::L),
        )
        .map_err(|error| format!("cannot log OFF time surface: {error}"))?;
        let combined_logged = self.surface_frames_logged.is_multiple_of(2);
        if combined_logged {
            rec.log(
                "events/surface/combined",
                &Image::from_rgb24(combined, resolution),
            )
            .map_err(|error| format!("cannot log combined time surface: {error}"))?;
            self.combined_surface_frames_logged =
                self.combined_surface_frames_logged.saturating_add(1);
        }
        self.surface_frames_logged = self.surface_frames_logged.saturating_add(1);
        let charge = u64::try_from(pixels)
            .unwrap_or(u64::MAX)
            .saturating_mul(if combined_logged { 5 } else { 2 });
        rec.log(
            "events/surface/status",
            &TextLog::new(format!(
                "surface={} sample_us={} terminal_partial={} tau_us={} formula=exp(-(t-last_event)/tau) seen_on_cells={} seen_off_cells={} unseen=0 image={}×{} full_resolution=true combined_every=2 estimated_bytes={}",
                self.surface_frames_logged,
                sample_us,
                terminal,
                self.plan.surface_tau_us,
                active_on,
                active_off,
                self.geometry.width,
                self.geometry.height,
                charge
            )),
        )
        .map_err(|error| format!("cannot log time surface status: {error}"))?;
        self.charge(charge, "time surface")
    }

    pub(super) fn log_maps(
        &mut self,
        rec: &RecordingStream,
        frame_start_us: u64,
        sample_us: u64,
        interval_us: u64,
        has_events: bool,
        terminal: bool,
    ) -> Result<(), String> {
        if self.map_frames_logged >= MAX_MAP_FRAMES {
            return Ok(());
        }
        let map_width = self.plan.map_width;
        let map_height = self.plan.map_height;
        let cell_size = self.plan.map_cell_size.max(1);
        let cells = self.plan.map_cells();
        let mut density = vec![0_u32; cells];
        let mut last_any = vec![u64::MAX; cells];
        let width = self.geometry.width as usize;
        for y in 0..self.geometry.height {
            let map_y = (y / cell_size) as usize;
            for x in 0..self.geometry.width {
                let index = (y as usize)
                    .saturating_mul(width)
                    .saturating_add(x as usize);
                let map_x = (x / cell_size) as usize;
                let map_index = map_y
                    .saturating_mul(map_width as usize)
                    .saturating_add(map_x);
                let (Some(&last_on), Some(&last_off), Some(&on_count), Some(&off_count)) = (
                    self.last_on_us.get(index),
                    self.last_off_us.get(index),
                    self.on_counts.get(index),
                    self.off_counts.get(index),
                ) else {
                    return Err(format!(
                        "event age map pixel index {index} exceeds visualization buffers"
                    ));
                };
                let last = match (last_on, last_off) {
                    (u64::MAX, u64::MAX) => u64::MAX,
                    (u64::MAX, off) => off,
                    (on, u64::MAX) => on,
                    (on, off) => on.max(off),
                };
                if last != u64::MAX {
                    let Some(entry) = last_any.get_mut(map_index) else {
                        return Err(format!(
                            "event age map cell index {map_index} exceeds {map_width}×{map_height} map grid"
                        ));
                    };
                    *entry = if *entry == u64::MAX {
                        last
                    } else {
                        (*entry).max(last)
                    };
                }
                let count = on_count.saturating_add(off_count);
                if count == 0 {
                    continue;
                }
                let Some(entry) = density.get_mut(map_index) else {
                    return Err(format!(
                        "event rate map cell index {map_index} exceeds {map_width}×{map_height} map grid"
                    ));
                };
                *entry = (*entry).saturating_add(count);
            }
        }
        let density_max = density.iter().copied().max().unwrap_or(0);
        let age_scale_us = self
            .plan
            .surface_tau_us
            .saturating_mul(4)
            .max(self.plan.cadence_us)
            .min(1_000_000);
        let mut age_image: Vec<u8> = Vec::with_capacity(cells.saturating_mul(3));
        let mut clipped = 0_u64;
        for last in last_any.iter().copied() {
            if last == u64::MAX {
                age_image.extend_from_slice(&[0, 0, 0]);
                continue;
            }
            let age = sample_us.saturating_sub(last);
            if age > age_scale_us {
                clipped = clipped.saturating_add(1);
            }
            let freshness = 1.0 - (age as f32 / age_scale_us.max(1) as f32).min(1.0);
            let color = freshness_color(freshness);
            age_image.extend_from_slice(&color);
        }
        let resolution = [map_width, map_height];
        rec.log(
            "events/maps/age_ms",
            &Image::from_rgb24(age_image, resolution),
        )
        .map_err(|error| format!("cannot log age map: {error}"))?;
        let mut charge = u64::try_from(cells).unwrap_or(u64::MAX).saturating_mul(3);
        let mut rate_max_hz = 0.0_f32;
        if has_events {
            let mut density_image = Vec::with_capacity(cells);
            let mut rate = Vec::with_capacity(cells);
            let seconds = interval_us.max(1) as f32 / 1_000_000.0;
            for &density_count in &density {
                density_image.push(log_scaled(density_count, density_max));
                let value = density_count as f32 / seconds;
                rate.push(value);
                rate_max_hz = rate_max_hz.max(value);
            }
            rec.log(
                "events/maps/density",
                &Image::from_elements(&density_image, resolution, rerun::datatypes::ColorModel::L),
            )
            .map_err(|error| format!("cannot log density map: {error}"))?;
            rec.log(
                "events/maps/rate_hz",
                &Image::from_elements(&rate, resolution, rerun::datatypes::ColorModel::L),
            )
            .map_err(|error| format!("cannot log rate map: {error}"))?;
            charge = charge
                .saturating_add(u64::try_from(cells).unwrap_or(u64::MAX))
                .saturating_add(u64::try_from(cells).unwrap_or(u64::MAX).saturating_mul(4));
        } else {
            rec.log("events/maps/density", &Image::clear_fields())
                .map_err(|error| format!("cannot clear empty density map: {error}"))?;
            rec.log("events/maps/rate_hz", &Image::clear_fields())
                .map_err(|error| format!("cannot clear empty rate map: {error}"))?;
        }
        self.map_frames_logged = self.map_frames_logged.saturating_add(1);
        rec.log(
            "events/maps/status",
            &TextLog::new(format!(
                "map={} interval=[{}, {}) interval_us={} terminal_partial={} grid={}×{} cell_px={} age_scale_us={} age_clipped_cells={} age_unseen=black age_bright=recent density_max_events={} density_scale=log1p rate_max_hz={:.6} density_and_rate_logged={} estimated_bytes={}",
                self.map_frames_logged,
                frame_start_us,
                sample_us,
                interval_us,
                terminal,
                map_width,
                map_height,
                cell_size,
                age_scale_us,
                clipped,
                density_max,
                rate_max_hz,
                has_events,
                charge
            )),
        )
        .map_err(|error| format!("cannot log map status: {error}"))?;
        self.charge(charge, "map frame")
    }

    pub(super) fn log_voxel(
        &mut self,
        rec: &RecordingStream,
        frame_start_us: u64,
        boundary_us: u64,
        terminal: bool,
    ) -> Result<(), String> {
        if self.voxel_frames_logged >= MAX_VOXEL_FRAMES {
            return Ok(());
        }
        let cells = self.plan.voxel_cells();
        let bins = self.plan.voxel_bins;
        let mut indices = Vec::new();
        let mut values = Vec::new();
        let mut colors = Vec::new();
        let mut combined = Vec::with_capacity(bins.saturating_mul(cells));
        let mut maximum = 0_u32;
        for (&on, &off) in self.voxel_on.iter().zip(self.voxel_off.iter()) {
            maximum = maximum.max(on.saturating_add(off));
        }
        for (slot, (&on, &off)) in self
            .voxel_on
            .iter()
            .zip(self.voxel_off.iter())
            .enumerate()
        {
            let total = on.saturating_add(off);
            combined.push(total);
            if on == 0 && off == 0 {
                continue;
            }
            let bin = slot / cells;
            let cell = slot % cells;
            let cell_x = (cell % self.plan.voxel_width as usize) as i32;
            let cell_y = (cell / self.plan.voxel_width as usize) as i32;
            indices.push([cell_x, cell_y, bin as i32]);
            values.push(total as f32);
            let on_fraction = on as f32 / total as f32;
            let off_fraction = off as f32 / total as f32;
            let brightness =
                ((total as f32 + 1.0).ln() / ((maximum.max(1) as f32) + 1.0).ln()).clamp(0.0, 1.0);
            let red = (255.0 * on_fraction * brightness).clamp(0.0, 255.0) as u8;
            let green =
                ((165.0 * on_fraction + 220.0 * off_fraction) * brightness).clamp(0.0, 255.0) as u8;
            let blue = (230.0 * off_fraction * brightness).clamp(0.0, 255.0) as u8;
            colors.push(Color::from_rgb(red, green, blue));
        }
        let total_voxels = indices.len();
        let stride = total_voxels.div_ceil(MAX_VOXELS_PER_FRAME).max(1);
        if stride > 1 {
            let filtered_indices = indices.iter().copied().step_by(stride).collect::<Vec<_>>();
            let filtered_values = values.iter().copied().step_by(stride).collect::<Vec<_>>();
            let filtered_colors = colors.iter().copied().step_by(stride).collect::<Vec<_>>();
            indices = filtered_indices;
            values = filtered_values;
            colors = filtered_colors;
        }
        let logged_voxels = indices.len();
        let max_value = maximum.max(1) as f32;
        let normalized = values
            .iter()
            .map(|value| (value / max_value).clamp(0.0, 1.0))
            .collect::<Vec<_>>();
        let bin_width_us = self.plan.cadence_us.max(1) as f32 / bins.max(1) as f32;
        let cell_size = self.plan.voxel_cell_size.max(1) as f32;
        let bin_width_ms = (bin_width_us / 1000.0).max(0.001);
        let voxel_size = [cell_size, cell_size, bin_width_ms];
        if logged_voxels == 0 {
            rec.log("events/voxel/map", &VoxelGridMap::clear_fields())
                .map_err(|error| format!("cannot clear empty voxel map: {error}"))?;
        } else {
            rec.log(
                "events/voxel/map",
                &VoxelGridMap::new(indices, voxel_size)
                    .with_values(normalized)
                    .with_colors(colors)
                    .with_value_range([0.0_f64, 1.0_f64]),
            )
            .map_err(|error| format!("cannot log voxel map: {error}"))?;
        }
        let tensor_values = combined
            .iter()
            .map(|value| (*value).min(u32::from(u16::MAX)) as u16)
            .collect::<Vec<_>>();
        let tensor = Tensor::new(TensorData::new(
            vec![
                bins as u64,
                self.plan.voxel_height as u64,
                self.plan.voxel_width as u64,
            ],
            TensorBuffer::U16(tensor_values.into()),
        ))
        .with_dim_names(["time_bin", "height", "width"]);
        rec.log("events/voxel/tensor", &tensor)
            .map_err(|error| format!("cannot log voxel tensor: {error}"))?;
        self.voxel_frames_logged = self.voxel_frames_logged.saturating_add(1);
        let charge = u64::try_from(logged_voxels)
            .unwrap_or(u64::MAX)
            .saturating_mul(ESTIMATED_VOXEL_BYTES)
            .saturating_add(
                u64::try_from(combined.len())
                    .unwrap_or(u64::MAX)
                    .saturating_mul(2),
            );
        rec.log(
            "events/voxel/status",
            &TextLog::new(format!(
                "voxel={} interval=[{}, {}) terminal_partial={} bins={} bin_width_us={:.3} grid={}×{} cell_px={} voxel_size_units=sensor_px,sensor_px,ms voxels_total={} voxels_logged={} voxel_stride={} max_counts_per_voxel={} polarity=on_orange/off_cyan tensor_shape={}×{}×{} tensor_values=combined_counts estimated_bytes={}",
                self.voxel_frames_logged,
                frame_start_us,
                boundary_us,
                terminal,
                bins,
                bin_width_us,
                self.plan.voxel_width,
                self.plan.voxel_height,
                self.plan.voxel_cell_size,
                total_voxels,
                logged_voxels,
                stride,
                maximum,
                bins,
                self.plan.voxel_height,
                self.plan.voxel_width,
                charge
            )),
        )
        .map_err(|error| format!("cannot log voxel status: {error}"))?;
        self.charge(charge, "voxel frame")
    }

    pub(super) fn log_trigger_window(
        &mut self,
        rec: &RecordingStream,
        window: TriggerWindow,
        complete: bool,
    ) -> Result<(), String> {
        if self.cutoff_reason.is_some() {
            self.trigger_windows_skipped = self.trigger_windows_skipped.saturating_add(1);
            return Ok(());
        }
        self.trigger_windows_logged = self.trigger_windows_logged.saturating_add(1);
        let base = format!("events/trigger_windows/{:03}", window.sequence);
        let offset_y =
            window.sequence as f32 * (self.geometry.height as f32 + TRIGGER_MONTAGE_GAP_PIXELS);
        rec.log_static(
            base.as_str(),
            &Transform3D::from_translation([0.0, offset_y, 0.0]),
        )
        .map_err(|error| {
            format!(
                "cannot position trigger window {}: {error}",
                window.sequence
            )
        })?;
        let mut samples = window.samples.values().copied().collect::<Vec<_>>();
        samples.sort_by_key(|event| event.t_us);
        let points = samples
            .iter()
            .map(|event| {
                [
                    f32::from(event.x),
                    f32::from(event.y),
                    (i128::from(event.t_us) - i128::from(window.trigger_us)) as f32 / 1000.0,
                ]
            })
            .collect::<Vec<_>>();
        let colors = samples
            .iter()
            .map(|event| {
                if event.on {
                    Color::from_rgb(255, 165, 0)
                } else {
                    Color::from_rgb(0, 220, 230)
                }
            })
            .collect::<Vec<_>>();
        if points.is_empty() {
            rec.log_static(format!("{base}/xy_time"), &Points3D::clear_fields())
                .map_err(|error| format!("cannot clear empty trigger window: {error}"))?;
        } else {
            rec.log_static(
                format!("{base}/xy_time"),
                &Points3D::new(points)
                    .with_colors(colors)
                    .with_radii(std::iter::repeat_n(0.9_f32, samples.len())),
            )
            .map_err(|error| format!("cannot log trigger window {}: {error}", window.sequence))?;
        }
        let width = self.geometry.width as f32;
        let height = self.geometry.height as f32;
        let plane = vec![
            [-0.5, -0.5, 0.0],
            [width - 0.5, -0.5, 0.0],
            [width - 0.5, height - 0.5, 0.0],
            [-0.5, height - 0.5, 0.0],
            [-0.5, -0.5, 0.0],
        ];
        rec.log_static(
            format!("{base}/trigger_plane"),
            &LineStrips3D::new([plane])
                .with_colors([Color::from_rgb(255, 235, 120)])
                .with_radii([0.6_f32]),
        )
        .map_err(|error| format!("cannot log trigger plane {}: {error}", window.sequence))?;
        let clipped = window.seen > samples.len() as u64;
        let partial = !complete;
        rec.log_static(
            format!("{base}/status"),
            &TextLog::new(format!(
                "trigger_window={} id={} trigger_sensor_time_us={} half_window_us={} observed={} sampled_points={} clipped={} partial={} montage_offset_y={:.3} z=relative_ms polarity=on_orange/off_cyan entity={base}/xy_time",
                window.sequence,
                window.id,
                window.trigger_us,
                self.plan.trigger_half_us,
                window.seen,
                samples.len(),
                clipped,
                partial,
                offset_y
            )),
        )
        .map_err(|error| format!("cannot log trigger window status: {error}"))?;
        self.trigger_points_logged = self
            .trigger_points_logged
            .saturating_add(samples.len() as u64);
        let charge = u64::try_from(samples.len())
            .unwrap_or(u64::MAX)
            .saturating_mul(ESTIMATED_POINT_BYTES)
            .saturating_add(256);
        self.charge(charge, "trigger window")
    }
}

pub(super) fn log_scaled(value: u32, maximum: u32) -> u8 {
    if value == 0 || maximum == 0 {
        return 0;
    }
    let scaled = (value as f32 + 1.0).ln() / (maximum as f32 + 1.0).ln() * 255.0;
    scaled.round().clamp(0.0, 255.0) as u8
}

pub(super) fn surface_value(sample_us: u64, last_us: u64, tau_us: f32) -> u8 {
    if last_us == u64::MAX || sample_us < last_us {
        return 0;
    }
    let age = sample_us.saturating_sub(last_us) as f32;
    let value = (-age / tau_us.max(1.0)).exp() * 255.0;
    value.round().clamp(0.0, 255.0) as u8
}

pub(super) fn freshness_color(freshness: f32) -> [u8; 3] {
    const STOPS: [(f32, [f32; 3]); 5] = [
        (0.0, [8.0, 2.0, 24.0]),
        (0.25, [86.0, 18.0, 160.0]),
        (0.5, [200.0, 50.0, 60.0]),
        (0.75, [250.0, 170.0, 20.0]),
        (1.0, [255.0, 255.0, 220.0]),
    ];
    let value = freshness.clamp(0.0, 1.0);
    for pair in STOPS.windows(2) {
        let [start_pair, end_pair] = pair else {
            continue;
        };
        let (start, start_color) = *start_pair;
        let (end, end_color) = *end_pair;
        if value <= end {
            let fraction = (value - start) / (end - start).max(f32::EPSILON);
            return [
                (start_color[0] + (end_color[0] - start_color[0]) * fraction) as u8,
                (start_color[1] + (end_color[1] - start_color[1]) * fraction) as u8,
                (start_color[2] + (end_color[2] - start_color[2]) * fraction) as u8,
            ];
        }
    }
    [255, 255, 220]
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
