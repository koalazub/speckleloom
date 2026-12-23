use std::{
    error::Error,
    fs,
    io::Write,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use native_replay::{
    bench::{ReplayBenchOptions, run_replay_bench},
    fixture::{FixtureConfig, write_fixture},
};

struct Arguments {
    input: Option<PathBuf>,
    fixture_events: Option<u64>,
    fixture_path: Option<PathBuf>,
    seek_samples: usize,
    max_events_per_batch: usize,
    wait_index: bool,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let arguments = parse_arguments()?;
    let temporary_fixture = arguments.input.is_none() && arguments.fixture_path.is_none();
    let fixture_events = arguments.fixture_events.unwrap_or(1_000_000);
    let fixture_path = match &arguments.input {
        Some(_) => None,
        None => Some(match &arguments.fixture_path {
            Some(path) => path.clone(),
            None => temporary_path(),
        }),
    };
    let fixture_report = match &fixture_path {
        Some(path) => {
            let config = FixtureConfig {
                events: fixture_events,
                events_per_message: 8_192,
                trigger_interval_us: 100_000,
                start_us: 0,
                width: 1_280,
                height: 720,
                chunk_size_bytes: 1024 * 1024,
                indexed: true,
                message_indexes: true,
                device_attachment: None,
            };
            Some(write_fixture(path, &config)?)
        }
        None => None,
    };
    let input = arguments
        .input
        .clone()
        .or_else(|| fixture_path.clone())
        .ok_or("input or fixture path is missing")?;
    let options = ReplayBenchOptions {
        seek_samples: arguments.seek_samples,
        max_events_per_batch: arguments.max_events_per_batch,
        wait_index: arguments.wait_index,
        fixture: fixture_report.is_some(),
    };
    let report = run_replay_bench(&input, options)?;
    let json = report.to_json()?;
    let mut stdout = std::io::stdout();
    stdout.write_all(json.as_bytes())?;
    stdout.flush()?;
    if temporary_fixture && let Some(path) = fixture_path.as_deref() {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn parse_arguments() -> Result<Arguments, Box<dyn Error>> {
    let mut input = None;
    let mut fixture_events = None;
    let mut fixture_path = None;
    let mut seek_samples = 100_usize;
    let mut max_events_per_batch = 65_536_usize;
    let mut wait_index = false;
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--input" => {
                input = Some(PathBuf::from(
                    arguments.next().ok_or("--input needs a path")?,
                ));
            }
            "--fixture-events" => {
                fixture_events = Some(
                    arguments
                        .next()
                        .ok_or("--fixture-events needs a count")?
                        .parse::<u64>()?,
                );
            }
            "--fixture-path" => {
                fixture_path = Some(PathBuf::from(
                    arguments.next().ok_or("--fixture-path needs a path")?,
                ));
            }
            "--seek-samples" => {
                seek_samples = arguments
                    .next()
                    .ok_or("--seek-samples needs a count")?
                    .parse::<usize>()?;
            }
            "--max-events-per-batch" => {
                max_events_per_batch = arguments
                    .next()
                    .ok_or("--max-events-per-batch needs a count")?
                    .parse::<usize>()?;
            }
            "--wait-index" => {
                wait_index = true;
            }
            other => return Err(format!("unknown argument {other}").into()),
        }
    }
    if input.is_none() && fixture_events.is_none() {
        fixture_events = Some(1_000_000);
    }
    Ok(Arguments {
        input,
        fixture_events,
        fixture_path,
        seek_samples,
        max_events_per_batch,
        wait_index,
    })
}

fn temporary_path() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    std::env::temp_dir().join(format!(
        "native-replay-bench-{}-{nanos}.mcap",
        std::process::id()
    ))
}
