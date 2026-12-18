use std::error::Error;
use std::process::Command;
use std::time::{Duration, Instant};

use prophesee_capture::rune_app::headless::HeadlessScene;
use prophesee_capture::rune_app::state::AppState;
use rune::{App, Env};

type TestResult<T> = Result<T, Box<dyn Error>>;

const HEADLESS_SIZE: (f32, f32) = (1100.0, 800.0);
const FRAME_STEP_SECONDS: f64 = 1.0 / 60.0;
const FRAME_SAMPLES: usize = 120;
const IDLE_FRAMES: usize = 60;
const MAX_LAUNCH_TO_FIRST_FRAME_MS: f64 = 2_000.0;
const MAX_FRAME_P50_MS: f64 = 100.0;
const MAX_FRAME_P95_MS: f64 = 200.0;
const MAX_IDLE_RSS_BYTES: u64 = 1_073_741_824;

fn percentile(samples: &mut [Duration], fraction: f64) -> Duration {
    samples.sort_unstable();
    let last = samples.len().saturating_sub(1);
    let index = ((last as f64) * fraction).round() as usize;
    samples
        .get(index.min(last))
        .copied()
        .unwrap_or(Duration::ZERO)
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1_000.0
}

fn resident_set_kib() -> TestResult<u64> {
    let output = Command::new("/bin/ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()?;
    if !output.status.success() {
        return Err(
            std::io::Error::other(format!("ps failed with status {}", output.status)).into(),
        );
    }
    let text = String::from_utf8(output.stdout)?;
    Ok(text.trim().parse::<u64>()?)
}

#[test]
fn rune_headless_perf_gate_records_launch_frames_idle_and_rss() -> TestResult<()> {
    let launch_started = Instant::now();
    let mut launch = App::new(prophesee_capture::rune_app::entry::spec())
        .headless_runtime(HEADLESS_SIZE, Env::new(true, 1.0));
    let _first_frame = launch.frame(0.0);
    let launch_ms = millis(launch_started.elapsed());
    if launch_ms > MAX_LAUNCH_TO_FIRST_FRAME_MS {
        return Err(std::io::Error::other(format!(
            "launch-to-first-frame {launch_ms:.2}ms exceeds {MAX_LAUNCH_TO_FIRST_FRAME_MS:.0}ms"
        ))
        .into());
    }

    launch.check_live_only(false);
    let settle_started = Instant::now();
    let _ = launch.frame(FRAME_STEP_SECONDS);
    let settle_ms = millis(settle_started.elapsed());
    let commits_after_first_frame = launch.stats.commits;
    for _ in 0..IDLE_FRAMES {
        let _ = launch.frame(FRAME_STEP_SECONDS);
    }
    let idle_commits = launch
        .stats
        .commits
        .saturating_sub(commits_after_first_frame);
    if idle_commits != 0 {
        return Err(
            std::io::Error::other(format!("idle frames committed {idle_commits} times")).into(),
        );
    }
    let rss_kib = resident_set_kib()?;
    let rss_bytes = rss_kib.saturating_mul(1024);
    if rss_bytes > MAX_IDLE_RSS_BYTES {
        return Err(std::io::Error::other(format!(
            "idle RSS {rss_bytes} bytes exceeds {MAX_IDLE_RSS_BYTES} bytes"
        ))
        .into());
    }

    let mut state = AppState::default();
    HeadlessScene::PreviewMotion.apply(&mut state);
    let mut frames = prophesee_capture::rune_app::entry::headless_app(state)
        .headless_runtime(HEADLESS_SIZE, Env::new(true, 1.0));
    let mut samples = Vec::with_capacity(FRAME_SAMPLES);
    for _ in 0..FRAME_SAMPLES {
        let started = Instant::now();
        let _ = frames.frame(FRAME_STEP_SECONDS);
        samples.push(started.elapsed());
    }
    let p50 = percentile(&mut samples, 0.5);
    let p95 = percentile(&mut samples, 0.95);
    let p50_ms = millis(p50);
    let p95_ms = millis(p95);
    let commits = frames.stats.commits;
    if p50_ms > MAX_FRAME_P50_MS || p95_ms > MAX_FRAME_P95_MS {
        return Err(std::io::Error::other(format!(
            "headless frame budget exceeded: p50 {p50_ms:.2}ms p95 {p95_ms:.2}ms"
        ))
        .into());
    }

    println!(
        "rune-headless-perf-gate launch_to_first_frame_ms={launch_ms:.3} settle_frame_ms={settle_ms:.3} frame_p50_ms={p50_ms:.3} frame_p95_ms={p95_ms:.3} frame_commits={commits} frame_samples={FRAME_SAMPLES} idle_commits={idle_commits} idle_frames={IDLE_FRAMES} idle_rss_kib={rss_kib}"
    );
    Ok(())
}
