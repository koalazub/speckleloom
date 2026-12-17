use std::{
    env, io,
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
    native_cleanup_owner, native_rerun,
    output::{
        OutputBus, OutputFailure, diagnostics_packet, finished_packet, output_writer, publish_error,
    },
    recorder_queue::RecorderQueue,
    session::run_camera,
    state::StreamStats,
};

pub(super) struct CameraArguments {
    pub(super) accumulation_ms: u32,
    pub(super) preview_fps: u16,
}

fn parse_arguments() -> Result<CameraArguments, String> {
    parse_argument_list(env::args().skip(1))
}

pub(super) fn parse_argument_list(
    arguments: impl Iterator<Item = String>,
) -> Result<CameraArguments, String> {
    let mut arguments = arguments;
    let mode = arguments.next().ok_or_else(|| {
        "usage: capture_native camera [--accumulation-ms N] [--preview-fps N]".to_owned()
    })?;
    if mode != "camera-isolated" {
        return Err(format!("unsupported native worker mode: {mode}"));
    }
    let mut accumulation_ms = 50;
    let mut preview_fps = 120;
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--accumulation-ms" => {
                let value = arguments
                    .next()
                    .ok_or_else(|| "--accumulation-ms requires a value".to_owned())?;
                accumulation_ms = value
                    .parse()
                    .map_err(|_| "--accumulation-ms must be an unsigned integer".to_owned())?;
            }
            "--preview-fps" => {
                let value = arguments
                    .next()
                    .ok_or_else(|| "--preview-fps requires a value".to_owned())?;
                preview_fps = value
                    .parse()
                    .map_err(|_| "--preview-fps must be an unsigned integer".to_owned())?;
            }
            other => {
                return Err(format!("unsupported native worker argument: {other}"));
            }
        }
    }
    if !(1..=240).contains(&preview_fps) {
        return Err("--preview-fps must be between 1 and 240".to_owned());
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
        Err(error) => Err(error.into()),
    };
    if let Err(error) = native_cleanup_owner::begin_cleanup() {
        result = Err(error.into());
    }
    let total_events = stats
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .acquisition
        .total_events;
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
    let final_diagnostics = diagnostics_packet(
        &stats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
        recorder_queue.pending_bytes(),
        final_generation,
        final_sequence,
    );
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
    let writer_result = writer
        .join()
        .unwrap_or_else(|_| Err(io::Error::other("native worker output thread panicked")));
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
