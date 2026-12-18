use std::{
    env, fmt, io,
    num::ParseIntError,
    process::ExitCode,
    sync::{Arc, Mutex},
    time::Instant,
};

use crate::diagnostic_category::DiagnosticCategory;

use super::{
    backend_paths,
    camera_session::NativeWorkerFailure,
    control::{WorkerCommand, decode_control},
    interrupts::InterruptNotifications,
    mutex_poison::MutexScope,
    native_cleanup_owner, native_rerun,
    output::{
        OutputBus, OutputFailure, diagnostics_packet, finished_packet, output_writer, publish_error,
    },
    recorder_queue::RecorderQueue,
    session::run_camera,
    state::{StreamStats, lock_stream_stats_observable, publish_lock_poison},
};

#[derive(Debug)]
pub(super) enum CameraArgumentsError {
    Usage,
    UnsupportedMode(String),
    UnsupportedArgument(String),
    MissingValue(&'static str),
    InvalidAccumulation(ParseIntError),
    InvalidPreviewFps(ParseIntError),
    PreviewFpsOutOfRange,
}

impl fmt::Display for CameraArgumentsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage => formatter
                .write_str("usage: capture_native camera [--accumulation-ms N] [--preview-fps N]"),
            Self::UnsupportedMode(mode) => {
                write!(formatter, "unsupported native worker mode: {mode}")
            }
            Self::UnsupportedArgument(argument) => {
                write!(formatter, "unsupported native worker argument: {argument}")
            }
            Self::MissingValue(flag) => write!(formatter, "{flag} requires a value"),
            Self::InvalidAccumulation(error) => {
                write!(
                    formatter,
                    "--accumulation-ms must be an unsigned integer: {error}"
                )
            }
            Self::InvalidPreviewFps(error) => {
                write!(
                    formatter,
                    "--preview-fps must be an unsigned integer: {error}"
                )
            }
            Self::PreviewFpsOutOfRange => {
                formatter.write_str("--preview-fps must be between 1 and 240")
            }
        }
    }
}

impl std::error::Error for CameraArgumentsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidAccumulation(error) | Self::InvalidPreviewFps(error) => Some(error),
            Self::Usage
            | Self::UnsupportedMode(_)
            | Self::UnsupportedArgument(_)
            | Self::MissingValue(_)
            | Self::PreviewFpsOutOfRange => None,
        }
    }
}

pub(super) struct CameraArguments {
    pub(super) accumulation_ms: u32,
    pub(super) preview_fps: u16,
}

fn parse_arguments() -> Result<CameraArguments, CameraArgumentsError> {
    parse_argument_list(env::args().skip(1))
}

pub(super) fn parse_argument_list(
    arguments: impl Iterator<Item = String>,
) -> Result<CameraArguments, CameraArgumentsError> {
    let mut arguments = arguments;
    let mode = arguments.next().ok_or(CameraArgumentsError::Usage)?;
    if mode != "camera-isolated" {
        return Err(CameraArgumentsError::UnsupportedMode(mode));
    }
    let mut accumulation_ms = 50;
    let mut preview_fps = 120;
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--accumulation-ms" => {
                let value = arguments
                    .next()
                    .ok_or(CameraArgumentsError::MissingValue("--accumulation-ms"))?;
                accumulation_ms = value
                    .parse()
                    .map_err(CameraArgumentsError::InvalidAccumulation)?;
            }
            "--preview-fps" => {
                let value = arguments
                    .next()
                    .ok_or(CameraArgumentsError::MissingValue("--preview-fps"))?;
                preview_fps = value
                    .parse()
                    .map_err(CameraArgumentsError::InvalidPreviewFps)?;
            }
            other => {
                return Err(CameraArgumentsError::UnsupportedArgument(other.to_owned()));
            }
        }
    }
    if !(1..=240).contains(&preview_fps) {
        return Err(CameraArgumentsError::PreviewFpsOutOfRange);
    }
    Ok(CameraArguments {
        accumulation_ms,
        preview_fps,
    })
}

fn run_owned_native_capture() -> ExitCode {
    let executable = match env::current_exe() {
        Ok(executable) => executable,
        Err(error) => {
            eprintln!("cannot resolve the isolated native capture executable: {error}");
            return ExitCode::FAILURE;
        }
    };
    let mut worker = std::process::Command::new(&executable);
    worker.arg("camera-isolated").args(env::args_os().skip(2));
    let directory = backend_paths::rerun_app().join("Contents/MacOS");
    let viewer = ["Rerun", "rerun"]
        .into_iter()
        .map(|name| directory.join(name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| directory.join("Rerun"));
    native_cleanup_owner::run(
        worker,
        move |port| {
            let mut command = std::process::Command::new(&executable);
            command.arg("viewer-exec").arg(&viewer).args([
                format!("--port={port}"),
                "--memory-limit=75%".into(),
                "--server-memory-limit=1GiB".into(),
                "--expect-data-soon".into(),
                "--hide-welcome-screen".into(),
            ]);
            command
        },
        |packet| {
            matches!(
                decode_control(packet),
                Ok(WorkerCommand::Shutdown | WorkerCommand::Fatal(_))
            )
        },
    )
}

pub(super) fn main() -> ExitCode {
    if env::args().nth(1).as_deref() == Some("viewer-exec") {
        return native_rerun::exec_viewer();
    }
    if env::args().nth(1).as_deref() == Some("camera") {
        return run_owned_native_capture();
    }
    if let Err(error) = native_cleanup_owner::require_owner() {
        eprintln!("{error}");
        return ExitCode::FAILURE;
    }
    let interrupts = match InterruptNotifications::new() {
        Ok(interrupts) => interrupts,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let started = Instant::now();
    let bus = Arc::new(OutputBus::default());
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let recorder_queue = Arc::new(RecorderQueue::new());
    let writer = output_writer(
        Arc::clone(&bus),
        Arc::clone(&stats),
        Arc::clone(&recorder_queue),
    );
    let mut result = match parse_arguments() {
        Ok(arguments) => run_camera(
            arguments.accumulation_ms,
            arguments.preview_fps,
            Arc::clone(&bus),
            Arc::clone(&stats),
            Arc::clone(&recorder_queue),
            &interrupts,
        ),
        Err(error) => Err(error.to_string().into()),
    };
    if let Err(error) = native_cleanup_owner::begin_cleanup() {
        result = Err(error.into());
    }
    let (total_events, poison) = {
        let (stats, poison) = lock_stream_stats_observable(&stats, MutexScope::EntryStats);
        (stats.acquisition.total_events, poison)
    };
    if let Some(poison) = poison {
        publish_lock_poison(&bus, &poison);
        if result.is_ok() {
            result = Err(NativeWorkerFailure::state(poison.to_string()));
        }
    }
    let terminal_failure = result
        .as_ref()
        .err()
        .map(NativeWorkerFailure::terminal_failure);
    let terminal_error = terminal_failure
        .as_ref()
        .map(|failure| failure.message().to_owned());
    let terminal_category = terminal_failure
        .as_ref()
        .map_or(DiagnosticCategory::NativeWorker, |failure| {
            failure.category()
        });
    if let Some(error) = terminal_error.as_deref() {
        publish_error(&bus, terminal_category, error);
        eprintln!("{error}");
    }
    let (final_generation, final_sequence) = bus.next_diagnostic_tag();
    let (final_diagnostics, poison) = {
        let (stats, poison) = lock_stream_stats_observable(&stats, MutexScope::EntryStats);
        let diagnostics = diagnostics_packet(
            &stats,
            recorder_queue.pending_bytes(),
            final_generation,
            final_sequence,
        );
        (diagnostics, poison)
    };
    if let Some(poison) = poison {
        publish_lock_poison(&bus, &poison);
    }
    let mut terminal_output_failure: Option<String> = None;
    match final_diagnostics {
        Ok(packet) => {
            if let Err(error) = bus.publish_critical(packet) {
                let message =
                    format!("native worker final diagnostics could not be published: {error}");
                eprintln!("{message}");
                bus.fail_output(OutputFailure::Write {
                    detail: message.clone(),
                });
                terminal_output_failure = Some(message);
            }
        }
        Err(error) => {
            let message = format!("native worker final diagnostics could not be encoded: {error}");
            eprintln!("{message}");
            bus.fail_output(OutputFailure::Write {
                detail: message.clone(),
            });
            terminal_output_failure = Some(message);
        }
    }
    match finished_packet(
        total_events,
        started.elapsed().as_secs_f64(),
        terminal_error.as_deref(),
    ) {
        Ok(terminal) => {
            if let Err(error) = bus.publish_terminal(terminal) {
                let message =
                    format!("native worker terminal packet could not be published: {error}");
                eprintln!("{message}");
                bus.fail_output(OutputFailure::Write {
                    detail: message.clone(),
                });
                terminal_output_failure.get_or_insert(message);
            }
        }
        Err(error) => {
            let message = format!("native worker terminal packet could not be encoded: {error}");
            eprintln!("{message}");
            bus.fail_output(OutputFailure::Write {
                detail: message.clone(),
            });
            terminal_output_failure.get_or_insert(message);
        }
    }
    bus.close();
    let writer_result = match writer.join() {
        Ok(result) => result,
        Err(payload) => {
            let detail = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("unknown panic payload");
            Err(io::Error::other(format!(
                "native worker output thread panicked: {detail}"
            )))
        }
    };
    if env::var_os("CAPTURE_NATIVE_METRICS").is_some() {
        eprintln!(
            "CAPTURE_NATIVE_METRICS {}",
            bus.diagnostics_counters().render()
        );
    }
    if let Err(error) = writer_result {
        eprintln!("native worker output failed: {error}");
        return ExitCode::FAILURE;
    }
    if terminal_output_failure.is_some() {
        return ExitCode::FAILURE;
    }
    if result.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
