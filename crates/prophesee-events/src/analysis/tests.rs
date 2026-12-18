use super::{AnalysisConfig, run_live_with_options};
use crate::SensorRecord;
use native_recording::NativeRecorder;
use native_stream_types::{
    MAX_NATIVE_BATCH_EVENTS, NativeBatch, NativeDeviceInfo, NativeEvent, NativeTrigger,
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::PathBuf,
    sync::mpsc::{self, TryRecvError},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

struct ViewerSpawnGuard {
    _file: fs::File,
}

impl ViewerSpawnGuard {
    fn acquire() -> Self {
        let path = std::env::temp_dir().join("prophesee-rerun-test-viewer.lock");
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
            .expect("open cross-process viewer lock");
        file.lock().expect("lock cross-process viewer");
        Self { _file: file }
    }
}

struct ScratchDirectory(PathBuf);

impl ScratchDirectory {
    fn new() -> Self {
        let sequence = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock after Unix epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "prophesee-live-analysis-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir(&path).expect("create live-analysis fixture directory");
        Self(path)
    }
}

impl Drop for ScratchDirectory {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!(
                "live analysis test cleanup failed for {}: {error}",
                self.0.display()
            );
        }
    }
}

fn rerun_app() -> PathBuf {
    std::env::var_os("PROPHESEE_RERUN_APP")
        .map(PathBuf::from)
        .expect("PROPHESEE_RERUN_APP must point at the pinned Rerun application")
}

#[test]
fn live_analysis_flushes_real_first_event_to_receiver_before_eof() {
    let _viewer_guard = ViewerSpawnGuard::acquire();
    let scratch = ScratchDirectory::new();
    let source = scratch.0.join("barrier-held.mcap");
    let mut recorder = NativeRecorder::start(
        &source,
        &NativeDeviceInfo {
            name: "synthetic-labeled-fixture".into(),
            serial: "real-rerun-receiver-test".into(),
            width: 8,
            height: 8,
        },
        None,
    )
    .expect("start the production native MCAP writer");
    let events = vec![
        NativeEvent {
            t_us: 100,
            x: 1,
            y: 2,
            on: true,
        },
        NativeEvent {
            t_us: 10_100,
            x: 2,
            y: 3,
            on: false,
        },
        NativeEvent {
            t_us: 20_100,
            x: 3,
            y: 4,
            on: true,
        },
        NativeEvent {
            t_us: 30_100,
            x: 4,
            y: 5,
            on: false,
        },
    ];
    let triggers = vec![
        NativeTrigger {
            t_us: 50,
            id: 3,
            rising: true,
        },
        NativeTrigger {
            t_us: 25_050,
            id: 4,
            rising: false,
        },
        NativeTrigger {
            t_us: 35_050,
            id: 5,
            rising: true,
        },
    ];
    recorder
        .submit(std::sync::Arc::new(NativeBatch {
            events,
            triggers,
            sensor_clock_us: 35_050,
            received_at: Instant::now(),
            health: None,
        }))
        .expect("submit the production event/trigger message");
    let receipt = recorder.finish().expect("finalize the test-owned MCAP");
    assert_eq!(receipt.events_written, 4);
    assert_eq!(receipt.triggers_written, 3);
    let source_before = fs::read(&source).expect("preserve original MCAP bytes");

    let viewer_executable = rerun_app().join("Contents/MacOS/Rerun");
    assert!(
        viewer_executable.is_file(),
        "missing pinned viewer at {}",
        viewer_executable.display()
    );
    let mut spawn_options = rerun::SpawnOptions {
        executable_path: Some(viewer_executable.to_string_lossy().into_owned()),
        new: true,
        wait_for_bind: true,
        detach_process: false,
        headless: true,
        ..Default::default()
    };
    spawn_options.extra_args.push("--test-receive".into());

    let (received_tx, received_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let analysis_config = AnalysisConfig {
        window_us: 10_000,
        ..AnalysisConfig::default()
    };
    let worker_source = source.clone();
    let worker = thread::spawn(move || {
        let result = run_live_with_options(
            &worker_source,
            &viewer_executable,
            analysis_config,
            &spawn_options,
            &mut |record| {
                let data = match record {
                    SensorRecord::Event(event) => format!(
                        "event:{}:{}:{}:{}",
                        event.t_us,
                        event.x,
                        event.y,
                        if event.on { "ON" } else { "OFF" }
                    ),
                    SensorRecord::Trigger(trigger) => format!(
                        "trigger:{}:{}:{}",
                        trigger.t_us,
                        trigger.id,
                        if trigger.rising { "rising" } else { "falling" }
                    ),
                };
                received_tx
                    .send(data)
                    .map_err(|error| format!("receiver barrier closed: {error}"))?;
                resume_rx
                    .recv()
                    .map_err(|error| format!("scan release barrier closed: {error}"))?;
                Ok(())
            },
        );
        done_tx.send(result).expect("return live analysis result");
    });

    let first_received = received_rx
        .recv_timeout(Duration::from_secs(60))
        .expect("actual pinned Rerun receiver acknowledged first event before scan EOF");
    assert_eq!(first_received, "event:100:1:2:ON");
    assert!(matches!(done_rx.try_recv(), Err(TryRecvError::Empty)));
    assert_eq!(
        fs::read(&source).expect("source remains read-only at barrier"),
        source_before
    );
    resume_tx
        .send(())
        .expect("release MCAP scanner after receiver receipt");
    let summary = done_rx
        .recv_timeout(Duration::from_secs(120))
        .expect("live analysis finalized after barrier release")
        .expect("live analysis and final source verification succeed");
    worker.join().expect("join live analysis thread");

    assert!(summary.output.is_none());
    assert_eq!(summary.output_bytes, 0);
    assert_eq!(summary.event_count, 4);
    assert_eq!(summary.trigger_count, 3);
    assert_eq!(summary.origin_sensor_us, Some(50));
    assert_eq!(summary.final_sensor_us, Some(35_050));
    assert_eq!(summary.logged_windows, 3);
    assert_eq!(summary.xy_raw_events, Some(4));
    assert_eq!(summary.xy_sampled_events, Some(4));
    assert!(summary.first_sdk_log_ms.is_some());
    assert!(summary.warm_log_ms.is_some());
    let source_digest: [u8; 32] = Sha256::digest(&source_before).into();
    assert_eq!(summary.source_sha256, crate::hex_digest(&source_digest));
    assert_eq!(
        fs::read(&source).expect("source remains unchanged after finalization"),
        source_before
    );
    assert!(
        fs::read_dir(&scratch.0)
            .expect("inspect live-analysis fixture directory")
            .filter_map(Result::ok)
            .all(|entry| entry
                .path()
                .extension()
                .is_none_or(|extension| extension != "rrd")),
        "live analysis unexpectedly created an RRD archive"
    );
}

#[test]
fn live_analysis_bounds_preview_when_registered_trigger_channel_is_empty() {
    let _viewer_guard = ViewerSpawnGuard::acquire();
    let scratch = ScratchDirectory::new();
    let source = scratch.0.join("dense-empty-trigger.mcap");
    let base_us = 1_000_000_u64;
    let event_count = 400_001_usize;
    let mut recorder = NativeRecorder::start(
        &source,
        &NativeDeviceInfo {
            name: "synthetic-labeled-fixture".into(),
            serial: "dense-empty-trigger-test".into(),
            width: 8,
            height: 8,
        },
        None,
    )
    .expect("start dense native MCAP with registered event and trigger channels");
    for start in (0..event_count).step_by(MAX_NATIVE_BATCH_EVENTS) {
        let end = start
            .saturating_add(MAX_NATIVE_BATCH_EVENTS)
            .min(event_count);
        let events = (start..end)
            .map(|index| NativeEvent {
                t_us: base_us + index as u64 * 10,
                x: (index % 8) as u16,
                y: ((index / 8) % 8) as u16,
                on: index % 2 == 0,
            })
            .collect::<Vec<_>>();
        let sensor_clock_us = events.last().expect("nonempty event batch").t_us;
        recorder
            .submit(std::sync::Arc::new(NativeBatch {
                events,
                triggers: Vec::new(),
                sensor_clock_us,
                received_at: Instant::now(),
                health: None,
            }))
            .expect("submit a bounded native event batch");
    }
    let receipt = recorder.finish().expect("finalize dense native MCAP");
    assert_eq!(receipt.events_written, event_count as u64);
    assert_eq!(receipt.triggers_written, 0);
    let source_before = fs::read(&source).expect("preserve original dense MCAP bytes");

    let viewer_executable = rerun_app().join("Contents/MacOS/Rerun");
    assert!(
        viewer_executable.is_file(),
        "missing pinned viewer at {}",
        viewer_executable.display()
    );
    let mut spawn_options = rerun::SpawnOptions {
        executable_path: Some(viewer_executable.to_string_lossy().into_owned()),
        new: true,
        wait_for_bind: true,
        detach_process: false,
        headless: true,
        ..Default::default()
    };
    spawn_options.extra_args.push("--test-receive".into());
    let analysis_config = AnalysisConfig {
        window_us: 10_000,
        ..AnalysisConfig::default()
    };
    let mut first_data_seen = false;
    let summary = run_live_with_options(
        &source,
        &viewer_executable,
        analysis_config,
        &spawn_options,
        &mut |_record| {
            first_data_seen = true;
            Ok(())
        },
    )
    .expect("live analysis completes with no trigger messages");

    assert!(first_data_seen, "Rerun received no useful data before EOF");
    assert_eq!(summary.event_count, event_count as u64);
    assert_eq!(summary.trigger_count, 0);
    assert_eq!(summary.origin_sensor_us, Some(base_us));
    assert_eq!(
        summary.final_sensor_us,
        Some(base_us + (event_count as u64 - 1) * 10)
    );
    assert_eq!(
        summary.source_sha256,
        crate::hex_digest(&Sha256::digest(&source_before).into())
    );
    assert_eq!(
        fs::read(&source).expect("source remains unchanged after dense analysis"),
        source_before
    );
    println!(
        "live_dense_empty_trigger=events={} triggers={} origin_us={} final_sensor_us={} source_bytes={}",
        summary.event_count,
        summary.trigger_count,
        summary.origin_sensor_us.expect("event origin is present"),
        summary.final_sensor_us.expect("event end is present"),
        source_before.len()
    );
}
