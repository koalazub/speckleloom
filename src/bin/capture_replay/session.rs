use std::{
    thread::JoinHandle,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use native_replay::{NativeReplayInfo, NativeReplayReader};

use super::{
    arguments::{ERROR_EXIT_CODE, WorkerMode, parse_arguments},
    output::OutputBus,
    preview::new_preview,
    protocol::{self, PlaybackSelection, VisualizationSettings},
    synthetic::run_synthetic,
    transport::start_control_reader,
    worker::{Worker, WorkerInit},
};

pub(super) fn session_generation() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos().min(u64::MAX as u128) as u64)
        .unwrap_or(1)
        .max(1)
}

fn decode_device(info: &NativeReplayInfo) -> Result<Option<protocol::DeviceInfo>, String> {
    let Some(bytes) = info.device_attachment.as_deref() else {
        return Ok(None);
    };
    let device = protocol::decode_device_attachment(bytes)?;
    if device.width != info.geometry.width() || device.height != info.geometry.height() {
        return Err("MCAP device attachment geometry disagrees with run_stats".to_owned());
    }
    Ok(Some(device))
}

fn emit_failure(
    output: &OutputBus,
    started: Instant,
    total_events: u64,
    category: &str,
    message: &str,
) {
    if let Ok(packet) = protocol::session_error(category, message) {
        let _ = output.send_control(packet);
    }
    if let Ok(packet) =
        protocol::session_finished(total_events, started.elapsed().as_secs_f64(), Some(message))
    {
        let _ = output.send_control(packet);
    }
    output.close();
}

fn join_output(output_thread: JoinHandle<()>) {
    let _ = output_thread.join();
}

pub(super) fn run() -> Result<u8, String> {
    let arguments = parse_arguments()?;
    if arguments.mode == WorkerMode::Synthetic {
        return run_synthetic(&arguments);
    }
    let input = arguments
        .input
        .as_deref()
        .ok_or_else(|| "replay requires --input".to_owned())?;
    let started = Instant::now();
    let (controls, wake) = start_control_reader()?;
    let (output, output_thread) = OutputBus::start(wake)?;
    let reader = match NativeReplayReader::open(input) {
        Ok(reader) => reader,
        Err(error) => {
            let message = format!("{error}");
            emit_failure(&output, started, 0, "acquisition", &message);
            join_output(output_thread);
            eprintln!("{message}");
            return Ok(2);
        }
    };
    let info = reader.info().clone();
    let requested_playback = arguments.playback;
    let sensor_end_exclusive = u128::from(info.sensor_end_us) + 1;
    let playback_start_us = requested_playback
        .in_point_us()
        .unwrap_or(info.sensor_start_us)
        .clamp(info.sensor_start_us, info.sensor_end_us);
    let playback_end_us_exclusive = requested_playback
        .out_point_us_exclusive()
        .unwrap_or(sensor_end_exclusive)
        .clamp(u128::from(playback_start_us) + 1, sensor_end_exclusive);
    let playback = match requested_playback {
        PlaybackSelection::Empty => PlaybackSelection::Empty,
        PlaybackSelection::InPoint { .. } => PlaybackSelection::InPoint {
            in_point_us: playback_start_us,
        },
        PlaybackSelection::OutPointExclusive { .. } => PlaybackSelection::OutPointExclusive {
            out_point_us_exclusive: playback_end_us_exclusive,
        },
        PlaybackSelection::Committed(_) => {
            match protocol::SensorTimeRange::new(playback_start_us, playback_end_us_exclusive) {
                Ok(range) => PlaybackSelection::Committed(range),
                Err(error) => {
                    let message = format!("invalid playback range: {error}");
                    emit_failure(&output, started, 0, "replay", &message);
                    join_output(output_thread);
                    return Ok(ERROR_EXIT_CODE);
                }
            }
        }
    };
    let playback_end_us = u64::try_from(playback_end_us_exclusive - 1)
        .map_err(|_| "playback range exceeds the sensor clock".to_owned())?;
    let generation = session_generation();
    let device = match decode_device(&info) {
        Ok(device) => device,
        Err(message) => {
            emit_failure(&output, started, 0, "acquisition", &message);
            join_output(output_thread);
            return Ok(ERROR_EXIT_CODE);
        }
    };
    let canonical_source = std::fs::canonicalize(&info.path).unwrap_or_else(|_| info.path.clone());
    let source_label = canonical_source.to_string_lossy().into_owned();
    let visualization = VisualizationSettings {
        target_fps: arguments.preview_fps as u16,
        accumulation_ms: arguments.accumulation_ms,
        ..VisualizationSettings::default()
    };
    let piezo_samples = match native_replay::read_piezo_samples(input) {
        Ok(samples) => samples,
        Err(error) => {
            let message = format!("piezo replay scan failed: {error}");
            emit_failure(&output, started, 0, "piezo", &message);
            join_output(output_thread);
            return Ok(ERROR_EXIT_CODE);
        }
    };
    let preview = match new_preview(&info, arguments.accumulation_ms) {
        Ok(preview) => preview,
        Err(message) => {
            emit_failure(&output, started, 0, "preview", &message);
            join_output(output_thread);
            return Ok(ERROR_EXIT_CODE);
        }
    };
    let mut worker = match Worker::new(WorkerInit {
        reader,
        generation,
        source_path: canonical_source,
        source_label,
        start_us: info.sensor_start_us,
        end_us: info.sensor_end_us,
        playback_start_us,
        playback_end_us,
        selection: playback,
        playback_loop: arguments.playback_loop,
        width: info.geometry.width(),
        height: info.geometry.height(),
        preview,
        visualization,
        preview_fps: arguments.preview_fps,
        accumulation_ms: arguments.accumulation_ms,
        output: output.clone(),
        piezo_samples,
    }) {
        Ok(worker) => worker,
        Err(message) => {
            emit_failure(&output, started, 0, "replay", &message);
            join_output(output_thread);
            return Ok(ERROR_EXIT_CODE);
        }
    };
    if playback_start_us > info.sensor_start_us
        && let Err(message) = worker.seek_initial(playback_start_us)
    {
        worker.close_export();
        emit_failure(
            &output,
            started,
            worker.total_events(),
            "acquisition",
            &message,
        );
        join_output(output_thread);
        return Ok(ERROR_EXIT_CODE);
    }
    if let Err(message) = worker.send_initial_messages(device.as_ref(), generation) {
        worker.close_export();
        emit_failure(&output, started, worker.total_events(), "replay", &message);
        join_output(output_thread);
        return Ok(ERROR_EXIT_CODE);
    }
    if let Err(message) = worker.run(&controls) {
        worker.close_export();
        emit_failure(&output, started, worker.total_events(), "replay", &message);
        join_output(output_thread);
        return Ok(ERROR_EXIT_CODE);
    }
    worker.close_export();
    let total_events = worker.total_events();
    let error = worker.last_error();
    let elapsed = started.elapsed().as_secs_f64();
    if std::env::var_os("CAPTURE_REPLAY_METRICS").is_some() {
        eprintln!(
            "CAPTURE_REPLAY_METRICS dropped_frames={} reader_peak_retained_bytes={} preview_retained_bytes={} {} {}",
            worker.dropped_frames(),
            worker.peak_retained_bytes(),
            worker.preview_retained_bytes(),
            worker.wake_summary(),
            worker.diagnostics_summary()
        );
    }
    let finished = protocol::session_finished(total_events, elapsed, error.as_deref())?;
    let delivered = worker.send_final(finished).is_ok();
    worker.close_output();
    join_output(output_thread);
    if error.is_some() || !delivered {
        Ok(ERROR_EXIT_CODE)
    } else {
        Ok(0)
    }
}
