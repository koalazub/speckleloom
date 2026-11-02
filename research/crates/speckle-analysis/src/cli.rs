use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "speckle-analysis")]
#[command(about = "Point-process, speckle-pattern and calibration analysis for EVK4 MCAP captures")]
pub struct Cli {
    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Subcommand)]
pub enum Cmd {
    Analyze(AnalyzeArgs),
    Sweep(SweepArgs),
    Workbench(WorkbenchArgs),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum TriggerEdgeChoice {
    Rising,
    Falling,
    Both,
}

#[derive(clap::Args)]
pub struct AnalyzeArgs {
    pub path: PathBuf,
    #[arg(long, value_enum, default_value_t = TriggerEdgeChoice::Rising)]
    pub edge: TriggerEdgeChoice,
    #[arg(long, default_value_t = 0.0)]
    pub offset_ms: f64,
    #[arg(long, default_value_t = 0.0)]
    pub calib_start_s: f64,
    #[arg(long, default_value_t = 0.8)]
    pub calib_s: f64,
    #[arg(long, default_value_t = 2.0)]
    pub rate_ratio: f64,
    #[arg(long, default_value_t = 8.0)]
    pub threshold: f64,
    #[arg(long, default_value_t = 10)]
    pub min_calib_events: u64,
    #[arg(long, default_value_t = 500)]
    pub g2_dt_us: u64,
    #[arg(long, default_value_t = 10_000)]
    pub fano_window_us: u64,
    #[arg(long, default_value_t = 10_000)]
    pub refractory_us: u64,
    #[arg(long)]
    pub json_out: Option<PathBuf>,
    #[arg(long)]
    pub svg_dir: Option<PathBuf>,
    #[arg(long)]
    pub rrd: Option<PathBuf>,
    #[arg(long)]
    pub html: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct SweepArgs {
    pub manifest: Option<PathBuf>,
    #[arg(long, default_value_t = 3.0)]
    pub snr_threshold: f64,
    #[arg(long, default_value_t = 0.0)]
    pub trim_start_s: f64,
    #[arg(long)]
    pub json_out: Option<PathBuf>,
    #[arg(long)]
    pub svg_dir: Option<PathBuf>,
    #[arg(long)]
    pub html: Option<PathBuf>,
    #[arg(long, default_value_t = false)]
    pub print_template: bool,
}

#[derive(clap::Args)]
pub struct WorkbenchArgs {
    #[arg(long, short = 'o')]
    pub out: PathBuf,
    #[arg(long)]
    pub title: Option<String>,
    #[arg(long, value_enum, default_value_t = TriggerEdgeChoice::Rising)]
    pub edge: TriggerEdgeChoice,
    #[arg(long, default_value_t = 0.0)]
    pub offset_ms: f64,
    #[arg(long, default_value_t = 0.0)]
    pub calib_start_s: f64,
    #[arg(long, default_value_t = 0.8)]
    pub calib_s: f64,
    #[arg(long, help = "Write a combined Rerun .rrd recording of every capture")]
    pub rrd: Option<PathBuf>,
    pub inputs: Vec<String>,
}
