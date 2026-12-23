use std::{
    fmt::{self, Display, Formatter, Write},
    path::{Path, PathBuf},
    time::Instant,
};

use native_stream_types::NativeBatch;

use crate::{NativeReplayError, NativeReplayReader, ReplayIndexPhase, ReplayOptions};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayBenchOptions {
    pub seek_samples: usize,
    pub max_events_per_batch: usize,
    pub wait_index: bool,
    pub fixture: bool,
}

impl ReplayBenchOptions {
    pub const DEFAULT: Self = Self {
        seek_samples: 100,
        max_events_per_batch: crate::DEFAULT_MAX_EVENTS_PER_BATCH,
        wait_index: false,
        fixture: false,
    };
}

impl Default for ReplayBenchOptions {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ReplayBenchError {
    #[error(transparent)]
    Replay(#[from] NativeReplayError),
    #[error("replay benchmark produced no batches")]
    NoBatches,
    #[error("seek to {target_us} produced no batch")]
    SeekProducedNoBatch { target_us: u64 },
    #[error("replay benchmark seek sample table exceeds available memory")]
    SeekSampleAllocation(#[source] std::collections::TryReserveError),
    #[error("replay benchmark percentile index is out of range")]
    PercentileOutOfRange,
    #[error("replay benchmark JSON output failed")]
    Format(#[source] fmt::Error),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReplayBenchReport {
    pub source: PathBuf,
    pub fixture: bool,
    pub source_bytes: u64,
    pub event_count: u64,
    pub trigger_count: u64,
    pub declared_event_count: u64,
    pub declared_trigger_count: u64,
    pub declared_message_count: u64,
    pub chunk_count: usize,
    pub index_bytes: usize,
    pub open_ms: f64,
    pub summary_load_ms: f64,
    pub open_chunks_decoded: usize,
    pub open_bytes_decompressed: u64,
    pub index_phase_at_first_batch: &'static str,
    pub index_wait_ms: f64,
    pub indexed_event_count: u64,
    pub indexed_trigger_count: u64,
    pub activity_bins: usize,
    pub first_batch_latency_ms: f64,
    pub batches: u64,
    pub sequential_elapsed_ms: f64,
    pub sequential_events_per_s: f64,
    pub seek_count: u64,
    pub seek_first_batch_p50_ms: f64,
    pub seek_first_batch_p95_ms: f64,
    pub peak_retained_bytes: usize,
    pub peak_reader_retained_bytes: usize,
    pub peak_batch_retained_bytes: usize,
    pub seek_strategy: &'static str,
    pub max_events_per_batch: usize,
}

impl ReplayBenchReport {
    pub fn write_json<W: Write>(&self, writer: &mut W) -> fmt::Result {
        let source = self.source.to_string_lossy();
        writeln!(writer, "{{")?;
        writeln!(writer, "  \"source\": {},", JsonString(&source))?;
        writeln!(writer, "  \"fixture\": {},", self.fixture)?;
        writeln!(writer, "  \"source_bytes\": {},", self.source_bytes)?;
        writeln!(writer, "  \"event_count\": {},", self.event_count)?;
        writeln!(writer, "  \"trigger_count\": {},", self.trigger_count)?;
        writeln!(
            writer,
            "  \"declared_event_count\": {},",
            self.declared_event_count
        )?;
        writeln!(
            writer,
            "  \"declared_trigger_count\": {},",
            self.declared_trigger_count
        )?;
        writeln!(
            writer,
            "  \"declared_message_count\": {},",
            self.declared_message_count
        )?;
        writeln!(writer, "  \"chunk_count\": {},", self.chunk_count)?;
        writeln!(writer, "  \"index_bytes\": {},", self.index_bytes)?;
        writeln!(writer, "  \"open_ms\": {:.3},", self.open_ms)?;
        writeln!(
            writer,
            "  \"summary_load_ms\": {:.3},",
            self.summary_load_ms
        )?;
        writeln!(
            writer,
            "  \"open_chunks_decoded\": {},",
            self.open_chunks_decoded
        )?;
        writeln!(
            writer,
            "  \"open_bytes_decompressed\": {},",
            self.open_bytes_decompressed
        )?;
        writeln!(
            writer,
            "  \"index_phase_at_first_batch\": {},",
            JsonString(self.index_phase_at_first_batch)
        )?;
        writeln!(writer, "  \"index_wait_ms\": {:.3},", self.index_wait_ms)?;
        writeln!(
            writer,
            "  \"indexed_event_count\": {},",
            self.indexed_event_count
        )?;
        writeln!(
            writer,
            "  \"indexed_trigger_count\": {},",
            self.indexed_trigger_count
        )?;
        writeln!(writer, "  \"activity_bins\": {},", self.activity_bins)?;
        writeln!(
            writer,
            "  \"first_batch_latency_ms\": {:.3},",
            self.first_batch_latency_ms
        )?;
        writeln!(writer, "  \"batches\": {},", self.batches)?;
        writeln!(
            writer,
            "  \"sequential_elapsed_ms\": {:.3},",
            self.sequential_elapsed_ms
        )?;
        writeln!(
            writer,
            "  \"sequential_events_per_s\": {:.3},",
            self.sequential_events_per_s
        )?;
        writeln!(writer, "  \"seek_count\": {},", self.seek_count)?;
        writeln!(
            writer,
            "  \"seek_first_batch_p50_ms\": {:.3},",
            self.seek_first_batch_p50_ms
        )?;
        writeln!(
            writer,
            "  \"seek_first_batch_p95_ms\": {:.3},",
            self.seek_first_batch_p95_ms
        )?;
        writeln!(
            writer,
            "  \"peak_retained_bytes\": {},",
            self.peak_retained_bytes
        )?;
        writeln!(
            writer,
            "  \"peak_reader_retained_bytes\": {},",
            self.peak_reader_retained_bytes
        )?;
        writeln!(
            writer,
            "  \"peak_batch_retained_bytes\": {},",
            self.peak_batch_retained_bytes
        )?;
        writeln!(
            writer,
            "  \"seek_strategy\": {},",
            JsonString(self.seek_strategy)
        )?;
        writeln!(
            writer,
            "  \"max_events_per_batch\": {}",
            self.max_events_per_batch
        )?;
        writeln!(writer, "}}")
    }

    pub fn to_json(&self) -> Result<String, ReplayBenchError> {
        let mut output = String::new();
        self.write_json(&mut output)
            .map_err(ReplayBenchError::Format)?;
        Ok(output)
    }
}

pub fn run_replay_bench(
    input: &Path,
    options: ReplayBenchOptions,
) -> Result<ReplayBenchReport, ReplayBenchError> {
    let replay_options = ReplayOptions {
        max_events_per_batch: options.max_events_per_batch,
        ..ReplayOptions::default()
    };
    let mut reader = NativeReplayReader::open_with_options(input, replay_options)?;
    let initial_info = reader.info().clone();
    let index_phase_at_first_batch = index_phase_label(initial_info.index_state.phase());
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
        return Err(ReplayBenchError::NoBatches);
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
    if options.wait_index {
        reader.index_now()?;
    }
    let index_wait_elapsed = index_wait_started.elapsed();
    let info = reader.info().clone();
    let activity_bins = info.activity_on.len();
    let seek_samples = options.seek_samples.max(1);
    let sensor_span = info.sensor_end_us.saturating_sub(info.sensor_start_us);
    let mut seek_latencies = Vec::new();
    seek_latencies
        .try_reserve_exact(seek_samples)
        .map_err(ReplayBenchError::SeekSampleAllocation)?;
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
            return Err(ReplayBenchError::SeekProducedNoBatch { target_us: target });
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
    let declared_event_count = match info.declared_event_count {
        Some(count) => count,
        None => 0,
    };
    let declared_trigger_count = match info.declared_trigger_count {
        Some(count) => count,
        None => 0,
    };
    let declared_message_count = match info.declared_message_count {
        Some(count) => count,
        None => 0,
    };
    Ok(ReplayBenchReport {
        source: input.to_path_buf(),
        fixture: options.fixture,
        source_bytes: info.source_bytes,
        event_count,
        trigger_count,
        declared_event_count,
        declared_trigger_count,
        declared_message_count,
        chunk_count: info.chunk_count,
        index_bytes: info.index_bytes,
        open_ms: info.catalog_build.as_secs_f64() * 1_000.0,
        summary_load_ms: info.summary_load.as_secs_f64() * 1_000.0,
        open_chunks_decoded: info.open_chunks_decoded,
        open_bytes_decompressed: info.open_bytes_decompressed,
        index_phase_at_first_batch,
        index_wait_ms: index_wait_elapsed.as_secs_f64() * 1_000.0,
        indexed_event_count: info.indexed_event_count,
        indexed_trigger_count: info.indexed_trigger_count,
        activity_bins,
        first_batch_latency_ms: first_batch_latency.as_secs_f64() * 1_000.0,
        batches: batch_count,
        sequential_elapsed_ms: sequential_seconds * 1_000.0,
        sequential_events_per_s: sequential_events_per_second,
        seek_count,
        seek_first_batch_p50_ms: p50,
        seek_first_batch_p95_ms: p95,
        peak_retained_bytes: peak_combined_bytes,
        peak_reader_retained_bytes: peak_reader_bytes,
        peak_batch_retained_bytes: peak_batch_bytes,
        seek_strategy: info.seek_strategy.as_str(),
        max_events_per_batch: options.max_events_per_batch,
    })
}

fn index_phase_label(phase: ReplayIndexPhase) -> &'static str {
    match phase {
        ReplayIndexPhase::Pending => "Pending",
        ReplayIndexPhase::Indexing => "Indexing",
        ReplayIndexPhase::Complete => "Complete",
        ReplayIndexPhase::Failed => "Failed",
        ReplayIndexPhase::Cancelled => "Cancelled",
    }
}

fn percentile(values: &[f64], percentile: f64) -> Result<f64, ReplayBenchError> {
    if values.is_empty() {
        return Ok(0.0);
    }
    let rank = ((percentile / 100.0) * values.len() as f64).ceil() as usize;
    let index = rank.saturating_sub(1).min(values.len().saturating_sub(1));
    values
        .get(index)
        .copied()
        .ok_or(ReplayBenchError::PercentileOutOfRange)
}

struct JsonString<'a>(&'a str);

impl Display for JsonString<'_> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_char('"')?;
        for character in self.0.chars() {
            match character {
                '"' => formatter.write_str("\\\"")?,
                '\\' => formatter.write_str("\\\\")?,
                '\n' => formatter.write_str("\\n")?,
                '\r' => formatter.write_str("\\r")?,
                '\t' => formatter.write_str("\\t")?,
                character if character.is_control() => {
                    write!(formatter, "\\u{:04x}", character as u32)?;
                }
                character => formatter.write_char(character)?,
            }
        }
        formatter.write_char('"')
    }
}
