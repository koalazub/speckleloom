use std::{
    error::Error,
    fs,
    path::PathBuf,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use native_replay::{
    NativeReplayReader, ReplayOptions,
    fixture::{FixtureConfig, write_fixture},
};
use native_stream_types::NativeBatch;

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
    let options = ReplayOptions {
        max_events_per_batch: arguments.max_events_per_batch,
        ..ReplayOptions::default()
    };
    let mut reader = NativeReplayReader::open_with_options(&input, options)?;
    let info = reader.info().clone();
    let initial_index_phase = format!("{:?}", info.index_state.phase());
    let mut batch = NativeBatch {
        events: Vec::new(),
        triggers: Vec::new(),
        sensor_clock_us: 0,
        received_at: Instant::now(),
        health: None,
    };
    let sequential_started = Instant::now();
    let first_started = Instant::now();
    let first_batch = reader.read_batch_into(&mut batch)?;
    let first_batch_latency = first_started.elapsed();
    if !first_batch {
        return Err("replay produced no batches".into());
    }
    let mut event_count = batch.events.len() as u64;
    let mut trigger_count = batch.triggers.len() as u64;
    let mut batch_count = 1_u64;
    let mut peak_batch_bytes = batch.retained_bytes();
    let mut peak_reader_bytes = reader.retained_bytes();
    let mut peak_combined_bytes = peak_batch_bytes.saturating_add(peak_reader_bytes);
    while reader.read_batch_into(&mut batch)? {
        event_count += batch.events.len() as u64;
        trigger_count += batch.triggers.len() as u64;
        batch_count += 1;
        peak_batch_bytes = peak_batch_bytes.max(batch.retained_bytes());
        peak_reader_bytes = peak_reader_bytes.max(reader.retained_bytes());
        peak_combined_bytes = peak_combined_bytes.max(
            batch
                .retained_bytes()
                .saturating_add(reader.retained_bytes()),
        );
    }
    let sequential_elapsed = sequential_started.elapsed();
    let index_wait_started = Instant::now();
    if arguments.wait_index {
        reader.index_now()?;
    }
    let index_wait_elapsed = index_wait_started.elapsed();
    let info = reader.info().clone();
    let activity_bins = info.activity_on.len();
    let seek_samples = arguments.seek_samples.max(1);
    let sensor_span = info.sensor_end_us.saturating_sub(info.sensor_start_us);
    let mut seek_latencies = Vec::with_capacity(seek_samples);
    let mut seek_count = 0_u64;
    for sample in 0..seek_samples {
        let numerator = (sample as u128) * (u128::from(sensor_span) + 1);
        let offset = (numerator / (seek_samples as u128 + 1)) as u64;
        let target = info.sensor_start_us.saturating_add(offset);
        let started = Instant::now();
        reader.seek(target)?;
        let produced = reader.read_batch_into(&mut batch)?;
        let elapsed = started.elapsed();
        if !produced {
            return Err(format!("seek to {target} produced no batch").into());
        }
        seek_count += 1;
        seek_latencies.push(elapsed.as_secs_f64() * 1_000.0);
        peak_batch_bytes = peak_batch_bytes.max(batch.retained_bytes());
        peak_reader_bytes = peak_reader_bytes.max(reader.retained_bytes());
        peak_combined_bytes = peak_combined_bytes.max(
            batch
                .retained_bytes()
                .saturating_add(reader.retained_bytes()),
        );
    }
    seek_latencies.sort_by(f64::total_cmp);
    let p50 = percentile(&seek_latencies, 50.0)?;
    let p95 = percentile(&seek_latencies, 95.0)?;
    let sequential_seconds = sequential_elapsed.as_secs_f64();
    let sequential_events_per_second = if sequential_seconds > 0.0 {
        event_count as f64 / sequential_seconds
    } else {
        0.0
    };
    let source_bytes = info.source_bytes;
    let fixture = fixture_report.is_some();
    println!("{{");
    println!("  \"source\": {},", json_string(&input.to_string_lossy()));
    println!("  \"fixture\": {fixture},");
    println!("  \"source_bytes\": {source_bytes},");
    println!("  \"event_count\": {event_count},");
    println!("  \"trigger_count\": {trigger_count},");
    println!(
        "  \"declared_event_count\": {},",
        info.declared_event_count.unwrap_or(0)
    );
    println!(
        "  \"declared_trigger_count\": {},",
        info.declared_trigger_count.unwrap_or(0)
    );
    println!(
        "  \"declared_message_count\": {},",
        info.declared_message_count.unwrap_or(0)
    );
    println!("  \"chunk_count\": {},", info.chunk_count);
    println!("  \"index_bytes\": {},", info.index_bytes);
    println!(
        "  \"open_ms\": {:.3},",
        info.catalog_build.as_secs_f64() * 1_000.0
    );
    println!(
        "  \"summary_load_ms\": {:.3},",
        info.summary_load.as_secs_f64() * 1_000.0
    );
    println!("  \"open_chunks_decoded\": {},", info.open_chunks_decoded);
    println!(
        "  \"open_bytes_decompressed\": {},",
        info.open_bytes_decompressed
    );
    println!(
        "  \"index_phase_at_first_batch\": {},",
        json_string(&initial_index_phase)
    );
    println!(
        "  \"index_wait_ms\": {:.3},",
        index_wait_elapsed.as_secs_f64() * 1_000.0
    );
    println!("  \"indexed_event_count\": {},", info.indexed_event_count);
    println!(
        "  \"indexed_trigger_count\": {},",
        info.indexed_trigger_count
    );
    println!("  \"activity_bins\": {activity_bins},");
    println!(
        "  \"first_batch_latency_ms\": {:.3},",
        first_batch_latency.as_secs_f64() * 1_000.0
    );
    println!("  \"batches\": {batch_count},");
    println!(
        "  \"sequential_elapsed_ms\": {:.3},",
        sequential_seconds * 1_000.0
    );
    println!("  \"sequential_events_per_s\": {sequential_events_per_second:.3},");
    println!("  \"seek_count\": {seek_count},");
    println!("  \"seek_first_batch_p50_ms\": {p50:.3},");
    println!("  \"seek_first_batch_p95_ms\": {p95:.3},");
    println!("  \"peak_retained_bytes\": {peak_combined_bytes},");
    println!("  \"peak_reader_retained_bytes\": {peak_reader_bytes},");
    println!("  \"peak_batch_retained_bytes\": {peak_batch_bytes},");
    println!(
        "  \"seek_strategy\": {},",
        json_string(info.seek_strategy.as_str())
    );
    println!(
        "  \"max_events_per_batch\": {}",
        arguments.max_events_per_batch
    );
    println!("}}");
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

fn percentile(values: &[f64], percentile: f64) -> Result<f64, &'static str> {
    if values.is_empty() {
        return Ok(0.0);
    }
    let rank = ((percentile / 100.0) * values.len() as f64).ceil() as usize;
    let index = rank.saturating_sub(1).min(values.len().saturating_sub(1));
    values
        .get(index)
        .copied()
        .ok_or("percentile index is out of range")
}

fn json_string(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len() + 2);
    escaped.push('"');
    for character in text.chars() {
        match character {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            character if character.is_control() => {
                escaped.push_str(&format!("\\u{:04x}", character as u32));
            }
            character => escaped.push(character),
        }
    }
    escaped.push('"');
    escaped
}
