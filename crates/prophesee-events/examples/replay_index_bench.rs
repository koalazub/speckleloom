use std::{
    env, fs,
    path::{Path, PathBuf},
    time::Instant,
};

use prophesee_events::replay_index::build_replay_index;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let input = env::args()
        .nth(1)
        .ok_or("usage: replay_index_bench <recording.mcap> [output.idx]")?;
    let input = PathBuf::from(input);
    let output = env::args().nth(2).map(PathBuf::from).unwrap_or_else(|| {
        env::temp_dir().join(format!("prophesee-replay-index-{}.idx", std::process::id()))
    });
    let started = Instant::now();
    let report = build_replay_index(&input, &output)?;
    let elapsed = started.elapsed();
    println!("path: {}", input.display());
    println!("chunk_count: {}", report.chunk_count);
    println!("entry_count: {}", report.entry_count);
    println!("message_count: {}", report.message_count);
    println!("event_count: {}", report.event_count);
    println!("trigger_count: {}", report.trigger_count);
    println!("sensor_start_us: {}", report.sensor_start_us);
    println!("sensor_end_us: {}", report.sensor_end_us);
    println!("declared_crc: 0x{:08x}", report.declared_crc);
    println!("calculated_crc: 0x{:08x}", report.calculated_crc);
    println!("crc_verified: {}", report.crc_verified);
    println!("workers: {}", report.workers);
    println!(
        "inspection_ms: {:.3}",
        report.inspection.as_secs_f64() * 1_000.0
    );
    println!(
        "first_chunk_ms: {:.3}",
        report.first_chunk.as_secs_f64() * 1_000.0
    );
    println!("decode_ms: {:.3}", report.decode.as_secs_f64() * 1_000.0);
    println!("crc_ms: {:.3}", report.crc.as_secs_f64() * 1_000.0);
    println!("total_ms: {:.3}", report.total.as_secs_f64() * 1_000.0);
    println!("wall_ms: {:.3}", elapsed.as_secs_f64() * 1_000.0);
    remove_if_temporary(&input, &output);
    Ok(())
}

fn remove_if_temporary(input: &Path, output: &Path) {
    if output != input
        && let Err(error) = fs::remove_file(output)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!(
            "cannot remove temporary replay index {}: {error}",
            output.display()
        );
    }
}
