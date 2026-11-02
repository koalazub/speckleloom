fn main() -> std::process::ExitCode {
    prophesee_events::importer::run_importer(std::env::args_os().skip(1))
}
