#[macro_use]
mod render;
mod analyze;
mod analyze_viz;
mod cli;
mod pattern_viz;
mod sweep;
mod sweep_viz;
mod workbench;

use clap::Parser;
use cli::{Cli, Cmd};

fn main() {
    let cli = Cli::parse();
    let outcome = match cli.cmd {
        Cmd::Analyze(args) => analyze::run(&args),
        Cmd::Sweep(args) => sweep::run(&args),
        Cmd::Workbench(args) => workbench::run(&args),
    };
    if let Err(err) = outcome {
        eprintln!("{err:?}");
        std::process::exit(1);
    }
}
