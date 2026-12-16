use std::{
    process::ExitCode,
    sync::atomic::{AtomicBool, Ordering},
};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_interrupt(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

fn install_interrupt_handler() -> Result<(), String> {
    let previous = unsafe {
        libc::signal(
            libc::SIGINT,
            handle_interrupt as *const () as libc::sighandler_t,
        )
    };
    if previous == libc::SIG_ERR {
        return Err("cannot install Ctrl-C cleanup handler".into());
    }
    Ok(())
}

fn main() -> ExitCode {
    if let Err(error) = install_interrupt_handler() {
        eprintln!("prophesee-events: {error}");
        return ExitCode::FAILURE;
    }
    match prophesee_events::run_cli_with_cancellation(&INTERRUPTED) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("prophesee-events: {error}");
            ExitCode::FAILURE
        }
    }
}
