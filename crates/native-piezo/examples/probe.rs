use std::time::{Duration, Instant};

use native_piezo::PiezoReader;

fn main() {
    let seconds: u64 = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(5);
    let (mut reader, receiver) = PiezoReader::start();
    println!("phase_at_start={:?}", reader.phase());
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut count: u64 = 0;
    let mut raw_min = u16::MAX;
    let mut raw_max = 0u16;
    let mut first_device_us: Option<u64> = None;
    let mut last_device_us: Option<u64> = None;
    while Instant::now() < deadline {
        match receiver.recv_timeout(Duration::from_millis(100)) {
            Ok(batch) => {
                for sample in batch.samples {
                    count += 1;
                    raw_min = raw_min.min(sample.raw);
                    raw_max = raw_max.max(sample.raw);
                    if first_device_us.is_none() {
                        first_device_us = Some(sample.device_us);
                    }
                    last_device_us = Some(sample.device_us);
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                println!("phase_now={:?}", reader.phase());
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    println!("phase_before_shutdown={:?}", reader.phase());
    let shutdown_error = reader.try_shutdown().err();
    println!(
        "samples={count} raw_min={raw_min} raw_max={raw_max} first_device_us={first_device_us:?} last_device_us={last_device_us:?} shutdown_error={shutdown_error:?}"
    );
    std::process::exit(if count > 0 && shutdown_error.is_none() {
        0
    } else {
        1
    });
}
