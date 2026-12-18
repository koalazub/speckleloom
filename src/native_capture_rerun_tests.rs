use super::*;
use std::sync::mpsc;

fn geometry() -> native_stream_types::SensorGeometry {
    native_stream_types::SensorGeometry::new(32, 24).expect("native capture rerun test operation")
}

fn fixture_batch(count: usize) -> Arc<NativeBatch> {
    Arc::new(NativeBatch {
        events: (0..count)
            .map(|index| native_stream_types::NativeEvent {
                t_us: index as u64 + 10_000,
                x: (index % 32) as u16,
                y: ((index / 32) % 24) as u16,
                on: true,
            })
            .collect(),
        triggers: vec![
            native_stream_types::NativeTrigger {
                t_us: 10_001,
                id: 1,
                rising: true,
            },
            native_stream_types::NativeTrigger {
                t_us: 10_002,
                id: 1,
                rising: false,
            },
        ],
        sensor_clock_us: count as u64 + 10_000,
        received_at: Instant::now(),
        health: None,
    })
}

fn finalized(
    lifecycle: &mut NativeRerunLifecycle,
    stats: &Arc<Mutex<StreamStats>>,
    bus: &OutputBus,
    path: &std::path::Path,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let marker = PathBuf::from(format!("{}.INCOMPLETE.txt", path.display()));
    loop {
        reap_native_rerun(lifecycle, geometry(), stats, bus);
        let Some(session) = lifecycle.session.as_ref() else {
            assert!(path.is_file(), "Rerun did not create {}", path.display());
            assert!(
                !marker.exists(),
                "Rerun retained an incomplete marker for {}",
                path.display()
            );
            return;
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "Rerun did not finalize: {}",
            path.display()
        );
        assert!(
            session.wait_until_finished(remaining),
            "Rerun did not finalize: {}",
            path.display()
        );
    }
}

fn wait_recording_started(stats: &Arc<Mutex<StreamStats>>, bus: &OutputBus, deadline: Instant) {
    let mut state = bus.state.lock().expect("output state");
    loop {
        if stats
            .lock()
            .expect("native capture rerun test operation")
            .recording
            .phase()
            == wire::RecordingPhase::Recording
        {
            return;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "recording did not start");
        let (next, _) = bus
            .changed
            .wait_timeout(state, remaining)
            .expect("output state");
        state = next;
    }
}

#[test]
fn production_handler_disables_and_reenables_after_reaping_old_session() {
    let directory = tempfile::tempdir().expect("native capture rerun test operation");
    let first = directory.path().join("first.rrd");
    let second = directory.path().join("second.rrd");
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = OutputBus::default();
    let mut lifecycle = NativeRerunLifecycle::new(ViewerDeployment::Headless);
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::RecordRerun(first.clone()),
        geometry(),
        &stats,
        &bus,
    );
    let generation = lifecycle
        .session
        .as_ref()
        .expect("native capture rerun test operation")
        .snapshot()
        .generation;
    lifecycle
        .session
        .as_ref()
        .expect("native capture rerun test operation")
        .submit(fixture_batch(4));
    assert!(
        lifecycle
            .session
            .as_ref()
            .expect("native capture rerun test operation")
            .wait_for_samples(1, Duration::from_secs(10))
    );
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::DisableRerun,
        geometry(),
        &stats,
        &bus,
    );
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::RecordRerun(second.clone()),
        geometry(),
        &stats,
        &bus,
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        reap_native_rerun(&mut lifecycle, geometry(), &stats, &bus);
        if lifecycle
            .session
            .as_ref()
            .is_some_and(|session| session.snapshot().generation > generation)
        {
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "old Rerun session did not finish");
        let session = lifecycle
            .session
            .as_ref()
            .expect("pending replacement session keeps the old one active");
        assert!(
            session.wait_until_finished(remaining),
            "old Rerun session did not finish"
        );
    }
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::DisableRerun,
        geometry(),
        &stats,
        &bus,
    );
    finalized(&mut lifecycle, &stats, &bus, &second);
    assert!(
        first
            .metadata()
            .expect("native capture rerun test operation")
            .len()
            > 0
            && second
                .metadata()
                .expect("native capture rerun test operation")
                .len()
                > 0
    );
}

#[test]
fn production_handler_finalizes_an_empty_headless_session() {
    let directory = tempfile::tempdir().expect("native capture rerun test operation");
    let path = directory.path().join("empty.rrd");
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = OutputBus::default();
    let mut lifecycle = NativeRerunLifecycle::new(ViewerDeployment::Headless);
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::RecordRerun(path.clone()),
        geometry(),
        &stats,
        &bus,
    );
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::DisableRerun,
        geometry(),
        &stats,
        &bus,
    );
    finalized(&mut lifecycle, &stats, &bus, &path);
    assert_eq!(
        stats
            .lock()
            .expect("native capture rerun test operation")
            .visualization
            .phase,
        wire::VisualizationPhase::Disabled
    );
}

#[test]
fn idle_disable_and_reenable_progress_only_from_lifecycle_notifications() {
    let directory = tempfile::tempdir().expect("native capture rerun test operation");
    let first = directory.path().join("first-idle.rrd");
    let second = directory.path().join("second-idle.rrd");
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = OutputBus::default();
    let (sender, receiver) = mpsc::sync_channel(16);
    let mut lifecycle = NativeRerunLifecycle::new(ViewerDeployment::Headless);
    lifecycle.wake = Arc::new(move || match sender.try_send(()) {
        Ok(()) => {}
        Err(mpsc::TrySendError::Full(())) => {}
        Err(mpsc::TrySendError::Disconnected(())) => {}
    });
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::RecordRerun(first.clone()),
        geometry(),
        &stats,
        &bus,
    );
    let generation = lifecycle
        .session
        .as_ref()
        .expect("native capture rerun test operation")
        .snapshot()
        .generation;
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::DisableRerun,
        geometry(),
        &stats,
        &bus,
    );
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::RecordRerun(second.clone()),
        geometry(),
        &stats,
        &bus,
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while lifecycle
        .session
        .as_ref()
        .is_none_or(|session| session.snapshot().generation <= generation)
    {
        receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("old session completion wakes the idle capture owner");
        reap_native_rerun(&mut lifecycle, geometry(), &stats, &bus);
    }
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::DisableRerun,
        geometry(),
        &stats,
        &bus,
    );
    while lifecycle.session.is_some() {
        receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("empty session finalization wakes the idle capture owner");
        reap_native_rerun(&mut lifecycle, geometry(), &stats, &bus);
    }
    for path in [first, second] {
        assert!(
            path.metadata()
                .expect("native capture rerun test operation")
                .len()
                > 0
        );
        assert!(!PathBuf::from(format!("{}.INCOMPLETE.txt", path.display())).exists());
    }
}

fn sensor_payloads(path: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    let bytes = std::fs::read(path).expect("native capture rerun test operation");
    mcap::MessageStream::new(&bytes)
        .expect("native capture rerun test operation")
        .filter_map(|message| {
            let message = message.expect("native capture rerun test operation");
            matches!(message.channel.topic.as_str(), "/events" | "/triggers")
                .then(|| (message.channel.topic.clone(), message.data.to_vec()))
        })
        .collect()
}

#[test]
fn visualization_sampling_preserves_exact_primary_mcap_events_and_triggers() {
    let directory = tempfile::tempdir().expect("native capture rerun test operation");
    let baseline_path = directory.path().join("baseline.mcap");
    let recorded_path = directory.path().join("recorded.mcap");
    let rerun_path = directory.path().join("view.rrd");
    let info = NativeDeviceInfo {
        name: "synthetic-labeled-fixture".into(),
        serial: "recording-independence".into(),
        width: 32,
        height: 24,
    };
    let batch = fixture_batch(8_192);
    let mut baseline = NativeRecorder::start(&baseline_path, &info, None)
        .expect("native capture rerun test operation");
    baseline
        .submit(batch.clone())
        .expect("native capture rerun test operation");
    baseline
        .finish()
        .expect("native capture rerun test operation");
    let queue = Arc::new(RecorderQueue::new());
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = Arc::new(OutputBus::default());
    let recording = {
        let queue = queue.clone();
        let stats = stats.clone();
        let bus = bus.clone();
        thread::spawn(move || recorder_worker(info, queue, stats, bus))
    };
    queue
        .push_control(RecorderInput::Start(
            recorded_path.clone(),
            recording_configuration_snapshot(
                None,
                None,
                HotPixelRecordingEvidence::Unavailable("no_completed_baseline"),
            )
            .expect("explicit unavailable recording snapshot"),
        ))
        .expect("native capture rerun test operation");
    let deadline = Instant::now() + Duration::from_secs(10);
    wait_recording_started(&stats, &bus, deadline);
    let mut lifecycle = NativeRerunLifecycle::new(ViewerDeployment::Headless);
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::RecordRerun(rerun_path.clone()),
        geometry(),
        &stats,
        &bus,
    );
    let mut requested = true;
    route_native_batch(
        &batch,
        lifecycle.session.as_ref(),
        &queue,
        &mut requested,
        &bus,
    );
    assert!(requested);
    assert!(
        lifecycle
            .session
            .as_ref()
            .expect("native capture rerun test operation")
            .wait_for_samples(4096, Duration::from_secs(10))
    );
    assert_eq!(
        lifecycle
            .session
            .as_ref()
            .expect("native capture rerun test operation")
            .snapshot()
            .sampled_events,
        4096
    );
    queue
        .push_control(RecorderInput::Stop)
        .expect("native capture rerun test operation");
    queue
        .push_control(RecorderInput::Shutdown)
        .expect("native capture rerun test operation");
    queue.close();
    recording
        .join()
        .expect("native capture rerun test operation");
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::DisableRerun,
        geometry(),
        &stats,
        &bus,
    );
    finalized(&mut lifecycle, &stats, &bus, &rerun_path);
    assert_eq!(
        sensor_payloads(&recorded_path),
        sensor_payloads(&baseline_path)
    );
    let recording = stats
        .lock()
        .expect("native capture rerun test operation")
        .recording
        .clone();
    assert_eq!(recording.derived.events_written, batch.events.len() as u64);
    assert_eq!(
        recording.derived.triggers_written,
        batch.triggers.len() as u64
    );
}
