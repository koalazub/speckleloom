use std::{
    process::ExitCode,
    sync::atomic::{AtomicBool, Ordering},
};

use anyhow::Context;

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_interrupt(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

fn install_interrupt_handler() -> anyhow::Result<()> {
    let previous = unsafe {
        libc::signal(
            libc::SIGINT,
            handle_interrupt as *const () as libc::sighandler_t,
        )
    };
    if previous == libc::SIG_ERR {
        return Err(std::io::Error::last_os_error())
            .context("cannot install Ctrl-C cleanup handler");
    }
    Ok(())
}

fn render_exit_error(error: &anyhow::Error) -> String {
    format!("{error:#}")
}

fn run_process() -> anyhow::Result<()> {
    install_interrupt_handler().context("prophesee-events process startup failed")?;
    prophesee_events::run_cli_with_cancellation(&INTERRUPTED)
        .map_err(anyhow::Error::msg)
        .context("prophesee-events process failed")
}

fn main() -> ExitCode {
    match run_process() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("prophesee-events: {}", render_exit_error(&error));
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use anyhow::Context;

    #[test]
    fn process_boundary_preserves_context_chain_and_leaf_cause() {
        let error =
            anyhow::Error::msg("leaf CLI failure").context("prophesee-events process failed");
        let rendered = super::render_exit_error(&error);
        assert!(rendered.contains("prophesee-events process failed"));
        assert!(rendered.contains("leaf CLI failure"));
    }

    #[test]
    fn process_boundary_keeps_plain_message_when_uncontextualized() {
        assert_eq!(
            super::render_exit_error(&anyhow::anyhow!("plain CLI failure")),
            "plain CLI failure"
        );
    }
}
