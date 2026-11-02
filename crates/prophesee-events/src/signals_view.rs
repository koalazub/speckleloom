use rerun::{Arrows2D, Color, Image, LineStrips2D, Points2D, RecordingStream, Scalars, TextLog};

use super::signals::{SignalConfig, SignalFrame};

pub const SIGNAL_TIMELINE: &str = "sensor_time_rel_us";
pub const SIGNAL_BALANCE_MAP_SCALE: usize = 4;

const SIGNAL_GRADIENT_STRIDE: usize = 2;
const SIGNAL_MIN_GRADIENT_MAGNITUDE: f32 = 0.01;
const SIGNAL_GRADIENT_ARROW_SCALE: f32 = 12.0;
const SIGNAL_GRADIENT_MAX_LENGTH: f32 = 6.0;

const SIGNAL_SCALAR_PATHS: [&str; 20] = [
    "signals/temporal/total_events",
    "signals/temporal/on_events",
    "signals/temporal/off_events",
    "signals/temporal/balance",
    "signals/temporal/centroid_x_px",
    "signals/temporal/centroid_y_px",
    "signals/temporal/on_centroid_x_px",
    "signals/temporal/on_centroid_y_px",
    "signals/temporal/off_centroid_x_px",
    "signals/temporal/off_centroid_y_px",
    "signals/temporal/dipole_x_px",
    "signals/temporal/dipole_y_px",
    "signals/temporal/dipole_magnitude_px",
    "signals/temporal/dipole_angle_deg",
    "signals/temporal/axis_deg",
    "signals/temporal/anisotropy",
    "signals/temporal/gradient_mean_x",
    "signals/temporal/gradient_mean_y",
    "signals/temporal/gradient_mean_magnitude",
    "signals/temporal/gradient_mean_angle_deg",
];

fn log_scalar(rec: &RecordingStream, path: &str, time_us: i64, value: f64) -> Result<(), String> {
    rec.set_time_sequence(SIGNAL_TIMELINE, time_us);
    rec.log(path, &Scalars::new([value]))
        .map_err(|error| format!("cannot log Rerun scalar {path}: {error}"))
}

fn clear_scalar(rec: &RecordingStream, path: &str, time_us: i64) -> Result<(), String> {
    rec.set_time_sequence(SIGNAL_TIMELINE, time_us);
    rec.log(path, &Scalars::clear_fields())
        .map_err(|error| format!("cannot clear Rerun scalar {path}: {error}"))
}

fn clear_values(rec: &RecordingStream, time_us: i64) -> Result<(), String> {
    for path in SIGNAL_SCALAR_PATHS {
        clear_scalar(rec, path, time_us)?;
    }
    clear_scalar(rec, "signals/temporal/spread_x_px", time_us)?;
    clear_scalar(rec, "signals/temporal/spread_y_px", time_us)?;
    Ok(())
}

fn clear_geometry(rec: &RecordingStream) -> Result<(), String> {
    rec.log("signals/field/balance", &Image::clear_fields())
        .map_err(|error| format!("cannot clear signal balance image: {error}"))?;
    rec.log("signals/field/on_centroid", &Points2D::clear_fields())
        .map_err(|error| format!("cannot clear signal ON centroid: {error}"))?;
    rec.log("signals/field/off_centroid", &Points2D::clear_fields())
        .map_err(|error| format!("cannot clear signal OFF centroid: {error}"))?;
    rec.log("signals/field/dipole", &Arrows2D::clear_fields())
        .map_err(|error| format!("cannot clear signal field dipole: {error}"))?;
    rec.log("signals/field/gradient", &Arrows2D::clear_fields())
        .map_err(|error| format!("cannot clear signal gradient field: {error}"))?;
    rec.log("signals/dipole/arrow", &Arrows2D::clear_fields())
        .map_err(|error| format!("cannot clear signal compass arrow: {error}"))?;
    Ok(())
}

pub fn log_signal_static(rec: &RecordingStream, config: SignalConfig) -> Result<(), String> {
    rec.log_static(
        "signals/dipole/axes",
        &LineStrips2D::new([
            vec![[-200.0_f32, 0.0], [200.0, 0.0]],
            vec![[0.0_f32, -200.0], [0.0, 200.0]],
        ])
        .with_colors([Color::from_rgb(72, 72, 80)]),
    )
    .map_err(|error| format!("cannot log signal compass axes: {error}"))?;
    rec.log_static(
        "signals/dipole/labels",
        &Points2D::new([[220.0_f32, 0.0], [0.0, 220.0]])
            .with_colors([Color::from_rgb(150, 150, 160)])
            .with_labels(["x", "y"]),
    )
    .map_err(|error| format!("cannot log signal compass labels: {error}"))?;
    rec.log_static(
        "signals/info",
        &TextLog::new(format!(
            "Signal window {} ({} µs), {} sensor-time bins of {} ({} µs), {} cell grid rendered at {SIGNAL_BALANCE_MAP_SCALE}× cell resolution. Polarity balance map color: magenta ON-dominant, cyan OFF-dominant, brightness from log event count; cells below {} events stay black. Global dipole is ON centroid minus OFF centroid in sensor pixels. Angle is atan2(dy, dx) in image coordinates (+y down). Polarity-gradient arrows show the local direction of increasing balance (OFF to ON) in balance-map cell coordinates; they are not motion vectors. Event-cloud axis and anisotropy come from the second spatial moments. These are descriptive derived signals, not contact force, calibrated displacement, shear direction or a validated trial result. The primary MCAP remains authoritative.",
            config.window_text(),
            config.window_us,
            config.bins_per_window(),
            config.bin_text(),
            config.bin_us,
            config.grid_text(),
            config.min_cell_events
        )),
    )
    .map_err(|error| format!("cannot log signal definitions: {error}"))?;
    Ok(())
}

pub fn log_signal_frame(
    rec: &RecordingStream,
    frame: &SignalFrame,
    relative_us: i64,
    geometry_width: u32,
    geometry_height: u32,
) -> Result<bool, String> {
    clear_values(rec, relative_us)?;
    clear_geometry(rec)?;
    log_scalar(
        rec,
        "signals/temporal/coverage_complete",
        relative_us,
        if frame.complete { 1.0 } else { 0.0 },
    )?;
    log_scalar(
        rec,
        "signals/temporal/observed_bins",
        relative_us,
        frame.observed_bins as f64,
    )?;
    if !frame.complete {
        rec.set_time_sequence(SIGNAL_TIMELINE, relative_us);
        rec.log(
            "signals/status",
            &TextLog::new(format!(
                "signal window incomplete · start_us={} end_us={} · window_us={} bin_us={} · bins={}/{} observed · events total={} ON={} OFF={} · direction and balance unavailable · grid={}×{} cells · derived descriptive signal, not force or calibrated displacement",
                frame.start_us,
                frame.end_us,
                frame.window_us,
                frame.bin_us,
                frame.observed_bins,
                frame.expected_bins,
                frame.total_events,
                frame.on_events,
                frame.off_events,
                frame.columns,
                frame.rows
            )),
        )
        .map_err(|error| format!("cannot log incomplete signal status: {error}"))?;
        return Ok(false);
    }
    for (path, value) in [
        ("signals/temporal/total_events", frame.total_events as f64),
        ("signals/temporal/on_events", frame.on_events as f64),
        ("signals/temporal/off_events", frame.off_events as f64),
    ] {
        log_scalar(rec, path, relative_us, value)?;
    }
    if let Some(balance) = frame.balance {
        log_scalar(
            rec,
            "signals/temporal/balance",
            relative_us,
            f64::from(balance),
        )?;
    }
    if let Some(centroid) = frame.centroid {
        log_scalar(
            rec,
            "signals/temporal/centroid_x_px",
            relative_us,
            f64::from(centroid[0]),
        )?;
        log_scalar(
            rec,
            "signals/temporal/centroid_y_px",
            relative_us,
            f64::from(centroid[1]),
        )?;
    }
    if let Some(on) = frame.on_centroid {
        log_scalar(
            rec,
            "signals/temporal/on_centroid_x_px",
            relative_us,
            f64::from(on[0]),
        )?;
        log_scalar(
            rec,
            "signals/temporal/on_centroid_y_px",
            relative_us,
            f64::from(on[1]),
        )?;
    }
    if let Some(off) = frame.off_centroid {
        log_scalar(
            rec,
            "signals/temporal/off_centroid_x_px",
            relative_us,
            f64::from(off[0]),
        )?;
        log_scalar(
            rec,
            "signals/temporal/off_centroid_y_px",
            relative_us,
            f64::from(off[1]),
        )?;
    }
    if let Some(axis) = frame.axis_rad {
        log_scalar(
            rec,
            "signals/temporal/axis_deg",
            relative_us,
            f64::from(axis.to_degrees()),
        )?;
    }
    if let Some(anisotropy) = frame.anisotropy {
        log_scalar(
            rec,
            "signals/temporal/anisotropy",
            relative_us,
            f64::from(anisotropy),
        )?;
    }
    if let Some(spread) = frame.spread {
        log_scalar(
            rec,
            "signals/temporal/spread_x_px",
            relative_us,
            f64::from(spread[0]),
        )?;
        log_scalar(
            rec,
            "signals/temporal/spread_y_px",
            relative_us,
            f64::from(spread[1]),
        )?;
    }
    if let Some(dipole) = frame.dipole {
        log_scalar(
            rec,
            "signals/temporal/dipole_x_px",
            relative_us,
            f64::from(dipole[0]),
        )?;
        log_scalar(
            rec,
            "signals/temporal/dipole_y_px",
            relative_us,
            f64::from(dipole[1]),
        )?;
        log_scalar(
            rec,
            "signals/temporal/dipole_magnitude_px",
            relative_us,
            f64::from(dipole[0].hypot(dipole[1])),
        )?;
        log_scalar(
            rec,
            "signals/temporal/dipole_angle_deg",
            relative_us,
            f64::from(dipole[1].atan2(dipole[0]).to_degrees()),
        )?;
    }
    let map = frame.balance_map_rgb(frame.min_cell_events, SIGNAL_BALANCE_MAP_SCALE);
    rec.log(
        "signals/field/balance",
        &Image::from_rgb24(
            map,
            [
                (frame.columns * SIGNAL_BALANCE_MAP_SCALE) as u32,
                (frame.rows * SIGNAL_BALANCE_MAP_SCALE) as u32,
            ],
        ),
    )
    .map_err(|error| format!("cannot log signal balance map: {error}"))?;
    let gradient = frame.polarity_gradient();
    let map_scale = SIGNAL_BALANCE_MAP_SCALE as f32;
    let mut gradient_origins = Vec::new();
    let mut gradient_vectors = Vec::new();
    for sample in &gradient.samples {
        if sample.events < frame.min_cell_events
            || sample.magnitude < SIGNAL_MIN_GRADIENT_MAGNITUDE
            || !sample.column.is_multiple_of(SIGNAL_GRADIENT_STRIDE)
            || !sample.row.is_multiple_of(SIGNAL_GRADIENT_STRIDE)
        {
            continue;
        }
        let origin = [
            (sample.column as f32 + 0.5) * map_scale,
            (sample.row as f32 + 0.5) * map_scale,
        ];
        let mut vector = [
            sample.gx * SIGNAL_GRADIENT_ARROW_SCALE,
            sample.gy * SIGNAL_GRADIENT_ARROW_SCALE,
        ];
        let magnitude = vector[0].hypot(vector[1]);
        if magnitude > SIGNAL_GRADIENT_MAX_LENGTH {
            let factor = SIGNAL_GRADIENT_MAX_LENGTH / magnitude;
            vector[0] *= factor;
            vector[1] *= factor;
        }
        gradient_origins.push(origin);
        gradient_vectors.push(vector);
    }
    if gradient_vectors.is_empty() {
        rec.log("signals/field/gradient", &Arrows2D::clear_fields())
            .map_err(|error| format!("cannot clear signal gradient field: {error}"))?;
    } else {
        let count = gradient_vectors.len();
        rec.log(
            "signals/field/gradient",
            &Arrows2D::from_vectors(gradient_vectors)
                .with_origins(gradient_origins)
                .with_colors(vec![Color::from_rgb(170, 255, 190); count]),
        )
        .map_err(|error| format!("cannot log signal gradient field: {error}"))?;
    }
    if let Some(mean) = gradient.mean {
        log_scalar(
            rec,
            "signals/temporal/gradient_mean_x",
            relative_us,
            f64::from(mean[0]),
        )?;
        log_scalar(
            rec,
            "signals/temporal/gradient_mean_y",
            relative_us,
            f64::from(mean[1]),
        )?;
        log_scalar(
            rec,
            "signals/temporal/gradient_mean_magnitude",
            relative_us,
            f64::from(mean[0].hypot(mean[1])),
        )?;
        log_scalar(
            rec,
            "signals/temporal/gradient_mean_angle_deg",
            relative_us,
            f64::from(mean[1].atan2(mean[0]).to_degrees()),
        )?;
    }
    if let (Some(on), Some(off), Some(dipole)) =
        (frame.on_centroid, frame.off_centroid, frame.dipole)
    {
        let scale_x = (frame.columns * SIGNAL_BALANCE_MAP_SCALE) as f32 / geometry_width as f32;
        let scale_y = (frame.rows * SIGNAL_BALANCE_MAP_SCALE) as f32 / geometry_height as f32;
        let on_grid = [on[0] * scale_x, on[1] * scale_y];
        let off_grid = [off[0] * scale_x, off[1] * scale_y];
        rec.log(
            "signals/field/on_centroid",
            &Points2D::new([on_grid])
                .with_colors([Color::from_rgb(255, 165, 0)])
                .with_labels(["ON"]),
        )
        .map_err(|error| format!("cannot log signal ON centroid: {error}"))?;
        rec.log(
            "signals/field/off_centroid",
            &Points2D::new([off_grid])
                .with_colors([Color::from_rgb(0, 210, 255)])
                .with_labels(["OFF"]),
        )
        .map_err(|error| format!("cannot log signal OFF centroid: {error}"))?;
        rec.log(
            "signals/field/dipole",
            &Arrows2D::from_vectors([[dipole[0] * scale_x, dipole[1] * scale_y]])
                .with_origins([off_grid])
                .with_colors([Color::from_rgb(255, 220, 0)]),
        )
        .map_err(|error| format!("cannot log signal field dipole: {error}"))?;
        rec.log(
            "signals/dipole/arrow",
            &Arrows2D::from_vectors([dipole])
                .with_origins([[0.0, 0.0]])
                .with_colors([Color::from_rgb(255, 220, 0)]),
        )
        .map_err(|error| format!("cannot log signal compass arrow: {error}"))?;
    }
    let dipole = frame.dipole.map_or_else(
        || "unavailable".to_owned(),
        |dipole| {
            format!(
                "({:.3},{:.3}) magnitude={:.3} angle_deg={:.3}",
                dipole[0],
                dipole[1],
                dipole[0].hypot(dipole[1]),
                dipole[1].atan2(dipole[0]).to_degrees()
            )
        },
    );
    let centroid = frame.centroid.map_or_else(
        || "unavailable".to_owned(),
        |centroid| format!("({:.3},{:.3})", centroid[0], centroid[1]),
    );
    let balance = frame
        .balance
        .map_or_else(|| "unavailable".to_owned(), |value| format!("{value:.6}"));
    let gradient_description = gradient.mean.map_or_else(
        || "unavailable".to_owned(),
        |mean| {
            format!(
                "({:.4},{:.4}) magnitude={:.4}",
                mean[0],
                mean[1],
                mean[0].hypot(mean[1])
            )
        },
    );
    rec.set_time_sequence(SIGNAL_TIMELINE, relative_us);
    rec.log(
        "signals/status",
        &TextLog::new(format!(
            "signal window complete · start_us={} end_us={} · window_us={} bin_us={} · bins={}/{} observed · events total={} ON={} OFF={} · balance={} · dipole_px={} · centroid_px={} · gradient_mean_balance_per_cell={} gradient_samples={} · axis_deg={} anisotropy={} · grid={}×{} cells · min_total_events={} min_polarity_events={} min_cell_events={} · derived descriptive signal, not force, calibrated displacement or shear direction; MCAP remains authoritative",
            frame.start_us,
            frame.end_us,
            frame.window_us,
            frame.bin_us,
            frame.observed_bins,
            frame.expected_bins,
            frame.total_events,
            frame.on_events,
            frame.off_events,
            balance,
            dipole,
            centroid,
            gradient_description,
            gradient.samples.len(),
            frame.axis_rad.map_or_else(
                || "unavailable".to_owned(),
                |axis| format!("{:.3}", axis.to_degrees())
            ),
            frame
                .anisotropy
                .map_or_else(|| "unavailable".to_owned(), |value| format!("{value:.6}")),
            frame.columns,
            frame.rows,
            frame.min_total_events,
            frame.min_polarity_events,
            frame.min_cell_events
        )),
    )
    .map_err(|error| format!("cannot log signal status: {error}"))?;
    Ok(true)
}
