use std::process::ExitCode;

fn main() -> ExitCode {
    match prophesee_events::run_cli() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("prophesee-events: {error}");
            ExitCode::FAILURE
        }
    }
}
