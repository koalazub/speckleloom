use std::{
    thread::JoinHandle,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use native_replay::{NativeReplayInfo, NativeReplayReader};

use super::{
    arguments::{ERROR_EXIT_CODE, WorkerMode, parse_arguments},
    output::OutputBus,
    preview::new_preview,
    protocol::{self, DiagnosticCategory, PlaybackSelection, VisualizationSettings},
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
    category: DiagnosticCategory,
    message: &str,
) -> Result<(), String> {
    let mut errors = Vec::new();
    match protocol::session_error(category, message) {
        Ok(packet) => {
            if let Err(error) = output.send_control(packet) {
                errors.push(format!("cannot publish replay error: {error}"));
            }
        }
        Err(error) => errors.push(format!("cannot encode replay error: {error}")),
    }
    match protocol::session_finished(total_events, started.elapsed().as_secs_f64(), Some(message)) {
        Ok(packet) => {
            if let Err(error) = output.send_control(packet) {
                errors.push(format!("cannot publish replay completion: {error}"));
            }
        }
        Err(error) => errors.push(format!("cannot encode replay completion: {error}")),
    }
    output.close();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

pub(super) fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else {
        "unknown panic payload".to_owned()
    }
}

pub(super) fn join_output(output: &OutputBus, output_thread: JoinHandle<()>) -> Result<(), String> {
    match output_thread.join() {
        Ok(()) => {}
        Err(panic) => {
            return Err(format!(
                "replay output thread panicked: {}",
                panic_message(panic.as_ref())
            ));
        }
    }
    if let Some(error) = output.failed() {
        return Err(format!("replay output failed: {error}"));
    }
    Ok(())
}

fn fail_session(
    output: &OutputBus,
    output_thread: JoinHandle<()>,
    started: Instant,
    total_events: u64,
    category: DiagnosticCategory,
    message: &str,
) -> Result<(), String> {
    let emitted = emit_failure(output, started, total_events, category, message);
    let joined = join_output(output, output_thread);
    let mut failures = Vec::new();
    if let Err(error) = emitted {
        failures.push(error);
    }
    if let Err(error) = joined {
        failures.push(error);
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(format!("{message}; {}", failures.join("; ")))
    }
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
            fail_session(
                &output,
                output_thread,
                started,
                0,
                DiagnosticCategory::Acquisition,
                &message,
            )?;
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
                    fail_session(
                        &output,
                        output_thread,
                        started,
                        0,
                        DiagnosticCategory::Replay,
                        &message,
                    )?;
                    return Ok(ERROR_EXIT_CODE);
                }
            }
        }
    };
    let playback_end_us = match u64::try_from(playback_end_us_exclusive - 1) {
        Ok(playback_end_us) => playback_end_us,
        Err(error) => {
            return Err(format!("playback range exceeds the sensor clock: {error}"));
        }
    };
    let generation = session_generation();
    let device = match decode_device(&info) {
        Ok(device) => device,
        Err(message) => {
            fail_session(
                &output,
                output_thread,
                started,
                0,
                DiagnosticCategory::Acquisition,
                &message,
            )?;
            return Ok(ERROR_EXIT_CODE);
        }
    };
    let canonical_source = match std::fs::canonicalize(&info.path) {
        Ok(path) => path,
        Err(error) => {
            eprintln!(
                "could not canonicalize replay source {}: {error}",
                info.path.display()
            );
            info.path.clone()
        }
    };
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
            fail_session(
                &output,
                output_thread,
                started,
                0,
                DiagnosticCategory::Piezo,
                &message,
            )?;
            return Ok(ERROR_EXIT_CODE);
        }
    };
    let lvdt_timeline = match native_replay::read_lvdt_timeline(input) {
        Ok(timeline) => timeline,
        Err(error) => {
            let message = format!("LVDT replay scan failed: {error}");
            fail_session(
                &output,
                output_thread,
                started,
                0,
                DiagnosticCategory::Replay,
                &message,
            )?;
            return Ok(ERROR_EXIT_CODE);
        }
    };
    let preview = match new_preview(&info, arguments.accumulation_ms) {
        Ok(preview) => preview,
        Err(message) => {
            fail_session(
                &output,
                output_thread,
                started,
                0,
                DiagnosticCategory::Preview,
                &message,
            )?;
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
        lvdt_timeline,
    }) {
        Ok(worker) => worker,
        Err(message) => {
            fail_session(
                &output,
                output_thread,
                started,
                0,
                DiagnosticCategory::Replay,
                &message,
            )?;
            return Ok(ERROR_EXIT_CODE);
        }
    };
    if playback_start_us > info.sensor_start_us
        && let Err(message) = worker.seek_initial(playback_start_us)
    {
        let message = match worker.close_export() {
            Ok(()) => message,
            Err(error) => format!("{message}; cannot close replay export: {error}"),
        };
        fail_session(
            &output,
            output_thread,
            started,
            worker.total_events(),
            DiagnosticCategory::Acquisition,
            &message,
        )?;
        return Ok(ERROR_EXIT_CODE);
    }
    if let Err(message) = worker.send_initial_messages(device.as_ref(), generation) {
        let message = match worker.close_export() {
            Ok(()) => message,
            Err(error) => format!("{message}; cannot close replay export: {error}"),
        };
        fail_session(
            &output,
            output_thread,
            started,
            worker.total_events(),
            DiagnosticCategory::Replay,
            &message,
        )?;
        return Ok(ERROR_EXIT_CODE);
    }
    if let Err(message) = worker.run(&controls) {
        let message = match worker.close_export() {
            Ok(()) => message,
            Err(error) => format!("{message}; cannot close replay export: {error}"),
        };
        fail_session(
            &output,
            output_thread,
            started,
            worker.total_events(),
            DiagnosticCategory::Replay,
            &message,
        )?;
        return Ok(ERROR_EXIT_CODE);
    }
    let close_export_error = worker.close_export().err();
    let total_events = worker.total_events();
    let error = worker.last_error().or(close_export_error);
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
    let delivered = worker.send_final(finished);
    worker.close_output();
    let joined = join_output(&output, output_thread);
    match (error, delivered, joined) {
        (None, Ok(()), Ok(())) => Ok(0),
        (Some(_), Ok(()), Ok(())) => Ok(ERROR_EXIT_CODE),
        (error, delivered, joined) => {
            let mut failures = Vec::new();
            if let Some(error) = error {
                failures.push(error);
            }
            if let Err(error) = delivered {
                failures.push(format!("cannot publish replay completion: {error}"));
            }
            if let Err(error) = joined {
                failures.push(error);
            }
            Err(failures.join("; "))
        }
    }
}

#[cfg(test)]
mod tests {
    use native_replay::replay_core::OutputError;

    use super::*;
    use std::sync::mpsc;

    #[test]
    fn fail_session_reports_closed_output_publish_failure() {
        let (wake, _receiver) = mpsc::sync_channel(4);
        let (output, output_thread) =
            OutputBus::start_with(wake, std::io::sink()).expect("replay output bus");
        output.close();
        let error = fail_session(
            &output,
            output_thread,
            Instant::now(),
            0,
            DiagnosticCategory::Replay,
            "synthetic replay failure",
        )
        .expect_err("closed output must surface publish failure");
        let closed = OutputError::Closed.to_string();
        assert_eq!(
            error,
            format!(
                "synthetic replay failure; cannot publish replay error: {closed}; \
                 cannot publish replay completion: {closed}"
            )
        );
    }
}
