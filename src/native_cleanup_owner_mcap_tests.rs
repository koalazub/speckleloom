use super::*;
use native_recording::{NativeRecorder, NativeRecordingPhase, SOURCE_KIND_METADATA_KEY};
use native_stream_types::{
    NativeBatch, NativeDeviceInfo, NativeEvent, NativeRecordingConfiguration, NativeTrigger,
};
use std::{path::Path, sync::Arc};

const INCOMPLETE_REASON: &str = "synthetic active recorder failure before stalled worker teardown";

fn batch(
    events: &[(u64, u16, u16, bool)],
    triggers: &[(u64, u8, bool)],
    sensor_clock_us: u64,
) -> Arc<NativeBatch> {
    Arc::new(NativeBatch {
        events: events
            .iter()
            .map(|&(t_us, x, y, on)| NativeEvent { t_us, x, y, on })
            .collect(),
        triggers: triggers
            .iter()
            .map(|&(t_us, id, rising)| NativeTrigger { t_us, id, rising })
            .collect(),
        sensor_clock_us,
        received_at: Instant::now(),
        health: None,
    })
}

pub(super) fn run_worker(scenario: &str, path: &Path, mut viewer: ViewerLease) {
    let device = NativeDeviceInfo {
        name: "synthetic-owned-cleanup-fixture".into(),
        serial: "native-cleanup-test".into(),
        width: 32,
        height: 24,
    };
    let configuration = NativeRecordingConfiguration {
        attachments: Vec::new(),
        metadata: vec![(SOURCE_KIND_METADATA_KEY.into(), "synthetic".into())],
    };
    let mut recorder = NativeRecorder::start(path, &device, Some(&configuration)).unwrap();
    assert!(recording_completion::marker_path(path).is_file());
    recorder
        .submit(batch(
            &[(100, 2, 3, true), (120, 5, 8, false), (130, 31, 23, true)],
            &[(110, 3, true), (129, 4, false)],
            130,
        ))
        .unwrap();
    let base = u64::from(u32::MAX) + 103;
    let far = base + u64::from(u32::MAX) + 1;
    recorder
        .submit(batch(
            &[
                (base, 9, 10, false),
                (base + 1, 11, 12, true),
                (far, 13, 14, false),
            ],
            &[(base + 2, 7, true), (far + 1, 8, false)],
            far + 1,
        ))
        .unwrap();
    assert_eq!(recorder.stats().phase, NativeRecordingPhase::Recording);
    diagnostic("fixture-ready; real native MCAP batches admitted; synthetic viewer ready");
    let mut command = [0; SHUTDOWN.len()];
    io::stdin().read_exact(&mut command).unwrap();
    assert_eq!(command, SHUTDOWN);
    begin_cleanup().unwrap();
    diagnostic(&format!("fixture-cleanup-stage={scenario}"));
    if scenario == "mcap-incomplete" {
        recorder.mark_incomplete(INCOMPLETE_REASON.into());
    } else {
        assert_eq!(scenario, "mcap-graceful");
    }
    let finalization = recorder.finalize();
    assert_eq!(finalization.stats.events_written, 6);
    assert_eq!(finalization.stats.triggers_written, 4);
    assert_eq!(finalization.stats.queue_bytes, 0);
    assert_eq!(
        finalization.stats.bytes_written,
        fs::metadata(path).unwrap().len()
    );
    if scenario == "mcap-incomplete" {
        assert_eq!(finalization.stats.phase, NativeRecordingPhase::Failed);
        assert_eq!(finalization.stats.error.as_deref(), Some(INCOMPLETE_REASON));
        assert_eq!(
            finalization.result.unwrap_err().to_string(),
            INCOMPLETE_REASON
        );
        assert!(recording_completion::marker_path(path).is_file());
        diagnostic(
            "fixture-native-finalization-failed; events=6; triggers=4; marker=retained; worker-stall=after-failed-finalize",
        );
        stall();
        unreachable!();
    }
    assert_eq!(finalization.stats.phase, NativeRecordingPhase::Completed);
    assert!(finalization.stats.error.is_none());
    let receipt = finalization.result.unwrap();
    assert_eq!(receipt.events_written, 6);
    assert_eq!(receipt.triggers_written, 4);
    assert_eq!(receipt.bytes_written, fs::metadata(path).unwrap().len());
    assert!(!recording_completion::marker_path(path).exists());
    assert!(!path.with_extension("mcap.incomplete.recovery").exists());
    viewer.stop().unwrap();
    diagnostic("fixture-finalization-receipt; native-mcap; events=6; triggers=4");
}

fn verify_native_readback(path: &Path, failed: bool) {
    if failed {
        assert!(recording_completion::marker_path(path).is_file());
        let (recording, storage) = rerun::RecordingStreamBuilder::new("owned-cleanup-marker-veto")
            .send_properties(false)
            .memory()
            .unwrap();
        let error = prophesee_events::importer::stream_source(path, recording, Default::default())
            .unwrap_err();
        assert!(
            error.contains("incomplete or finalization is unconfirmed"),
            "{error}"
        );
        assert!(
            storage
                .take()
                .into_iter()
                .all(|message| !matches!(message, rerun::log::LogMsg::ArrowMsg(_, _)))
        );
        println!("native_importer=marker-rejected published_event_batches=0");
        return;
    }
    let mut reader =
        native_replay::NativeReplayReader::open(path).expect("open finalized native MCAP");
    let info = reader.info().clone();
    assert_eq!((info.geometry.width(), info.geometry.height()), (32, 24));
    let mut batch = NativeBatch {
        events: Vec::new(),
        triggers: Vec::new(),
        sensor_clock_us: 0,
        received_at: Instant::now(),
        health: None,
    };
    let mut events = Vec::new();
    let mut triggers = Vec::new();
    while reader
        .read_batch_into(&mut batch)
        .expect("read native MCAP batch")
    {
        events.extend(
            batch
                .events
                .iter()
                .map(|event| (event.t_us, event.x, event.y, event.on)),
        );
        triggers.extend(
            batch
                .triggers
                .iter()
                .map(|trigger| (trigger.t_us, trigger.id, trigger.rising)),
        );
    }
    let base = u64::from(u32::MAX) + 103;
    let far = base + u64::from(u32::MAX) + 1;
    assert_eq!(
        events,
        vec![
            (100, 2, 3, true),
            (120, 5, 8, false),
            (130, 31, 23, true),
            (base, 9, 10, false),
            (base + 1, 11, 12, true),
            (far, 13, 14, false),
        ]
    );
    assert_eq!(
        triggers,
        vec![
            (110, 3, true),
            (129, 4, false),
            (base + 2, 7, true),
            (far + 1, 8, false),
        ]
    );
    println!("native_readback_events=6 triggers=4 indexed_footer=readable");
}

fn exercise_mcap(scenario: &str, failed: bool) {
    let mut fixture = Fixture::start(scenario);
    let mut log = Vec::new();
    fixture.await_line("fixture-ready", Instant::now() + EVENT_DEADLINE, &mut log);
    let started = Instant::now();
    fixture
        .child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(&SHUTDOWN)
        .unwrap();
    fixture.await_line("fixture-cleanup-stage=", started + EVENT_DEADLINE, &mut log);
    fixture.await_line("owned children reaped;", started + EVENT_DEADLINE, &mut log);
    let status = fixture.finish();
    let elapsed = started.elapsed();
    log.extend(fixture.lines.try_iter());
    assert!(elapsed < EVENT_DEADLINE, "elapsed={elapsed:?}; log={log:?}");
    let receipt = log.iter().any(|line| {
        line.contains("fixture-finalization-receipt; native-mcap; events=6; triggers=4")
    });
    assert_eq!(receipt, !failed, "log={log:?}");
    assert_eq!(
        recording_completion::marker_path(&fixture.path).exists(),
        failed
    );
    if failed {
        assert_eq!(status.code(), Some(124), "log={log:?}");
        assert!(elapsed >= CLEANUP_BUDGET);
        let failed_finalization = log
            .iter()
            .position(|line| {
                line.contains(
                    "fixture-native-finalization-failed; events=6; triggers=4; marker=retained",
                )
            })
            .unwrap();
        let viewer_reaped = log
            .iter()
            .position(|line| line.contains("owned viewer reaped;"))
            .unwrap();
        let capture_killed = log
            .iter()
            .position(|line| line.contains("cleanup deadline exceeded;"))
            .unwrap();
        assert!(failed_finalization < capture_killed);
        assert!(viewer_reaped < capture_killed);
    } else {
        assert!(status.success(), "{status}; log={log:?}");
        assert!(
            !log.iter().any(|line| {
                line.contains("cleanup deadline exceeded;")
                    || line.contains("watchdog requested cleanup escalation;")
            }),
            "elapsed={elapsed:?}; log={log:?}"
        );
        assert!(
            !fixture
                .path
                .with_extension("mcap.incomplete.recovery")
                .exists()
        );
    }
    let original = fs::read(&fixture.path).unwrap();
    assert!(original.starts_with(b"\x89MCAP0\r\n"));
    assert!(original.ends_with(b"\x89MCAP0\r\n"));
    verify_native_readback(&fixture.path, failed);
    assert_eq!(fs::read(&fixture.path).unwrap(), original);
    eprintln!(
        "scenario={scenario} elapsed_ms={} status={status} log={log:?}",
        elapsed.as_millis()
    );
    let directory = fixture._directory.path().to_path_buf();
    drop(fixture);
    assert!(!directory.exists());
}

#[test]
fn graceful_owned_native_mcap_has_exact_events_triggers_and_success_receipt() {
    exercise_mcap("mcap-graceful", false);
}

#[test]
fn forced_owned_worker_retains_failed_native_mcap_marker_despite_readable_footer() {
    exercise_mcap("mcap-incomplete", true);
}
