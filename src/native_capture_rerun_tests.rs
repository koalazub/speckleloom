use super::*;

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
        reap_native_rerun(lifecycle, (32, 24), stats, bus);
        if lifecycle.session.is_none() && path.is_file() && !marker.exists() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "Rerun did not finalize: {}",
            path.display()
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn production_handler_disables_and_reenables_after_reaping_old_session() {
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("first.rrd");
    let second = directory.path().join("second.rrd");
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = OutputBus::default();
    let mut lifecycle = NativeRerunLifecycle::new(false);
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::EnableRerun(Some(first.clone())),
        (32, 24),
        &stats,
        &bus,
    );
    let generation = lifecycle.session.as_ref().unwrap().snapshot().generation;
    lifecycle.session.as_ref().unwrap().submit(fixture_batch(4));
    assert!(
        lifecycle
            .session
            .as_ref()
            .unwrap()
            .wait_for_samples(1, Duration::from_secs(10))
    );
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::DisableRerun,
        (32, 24),
        &stats,
        &bus,
    );
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::EnableRerun(Some(second.clone())),
        (32, 24),
        &stats,
        &bus,
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        reap_native_rerun(&mut lifecycle, (32, 24), &stats, &bus);
        if lifecycle
            .session
            .as_ref()
            .is_some_and(|session| session.snapshot().generation > generation)
        {
            break;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::DisableRerun,
        (32, 24),
        &stats,
        &bus,
    );
    finalized(&mut lifecycle, &stats, &bus, &second);
    assert!(first.metadata().unwrap().len() > 0 && second.metadata().unwrap().len() > 0);
}

#[test]
fn production_handler_finalizes_an_empty_headless_session() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("empty.rrd");
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = OutputBus::default();
    let mut lifecycle = NativeRerunLifecycle::new(false);
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::EnableRerun(Some(path.clone())),
        (32, 24),
        &stats,
        &bus,
    );
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::DisableRerun,
        (32, 24),
        &stats,
        &bus,
    );
    finalized(&mut lifecycle, &stats, &bus, &path);
    assert_eq!(
        stats.lock().unwrap().visualization.phase,
        wire::VisualizationPhase::Disabled
    );
}

#[test]
fn production_lifecycle_renders_full_hd_geometry_before_finalizing() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("full-hd.rrd");
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = OutputBus::default();
    let mut lifecycle = NativeRerunLifecycle::new(false);
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::EnableRerun(Some(path.clone())),
        (1_280, 720),
        &stats,
        &bus,
    );
    let batch = Arc::new(NativeBatch {
        events: vec![
            native_stream_types::NativeEvent {
                t_us: 10_000,
                x: 0,
                y: 0,
                on: true,
            },
            native_stream_types::NativeEvent {
                t_us: 10_001,
                x: 1_279,
                y: 0,
                on: false,
            },
            native_stream_types::NativeEvent {
                t_us: 10_002,
                x: 0,
                y: 719,
                on: true,
            },
            native_stream_types::NativeEvent {
                t_us: 10_003,
                x: 1_279,
                y: 719,
                on: false,
            },
        ],
        triggers: vec![native_stream_types::NativeTrigger {
            t_us: 10_000,
            id: 1,
            rising: true,
        }],
        sensor_clock_us: 10_003,
        received_at: Instant::now(),
        health: None,
    });
    lifecycle
        .session
        .as_ref()
        .unwrap()
        .submit(Arc::clone(&batch));
    assert!(
        lifecycle
            .session
            .as_ref()
            .unwrap()
            .wait_for_samples(4, Duration::from_secs(20))
    );
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::DisableRerun,
        (1_280, 720),
        &stats,
        &bus,
    );
    finalized(&mut lifecycle, &stats, &bus, &path);
    assert!(path.metadata().unwrap().len() > 0);
    assert_eq!(
        stats.lock().unwrap().visualization.phase,
        wire::VisualizationPhase::Disabled
    );
}

#[test]
fn idle_disable_and_reenable_progress_only_from_lifecycle_notifications() {
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("first-idle.rrd");
    let second = directory.path().join("second-idle.rrd");
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = OutputBus::default();
    let (sender, receiver) = mpsc::sync_channel(16);
    let mut lifecycle = NativeRerunLifecycle::new(false);
    lifecycle.wake = Arc::new(move || {
        let _ = sender.try_send(());
    });
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::EnableRerun(Some(first.clone())),
        (32, 24),
        &stats,
        &bus,
    );
    let generation = lifecycle.session.as_ref().unwrap().snapshot().generation;
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::DisableRerun,
        (32, 24),
        &stats,
        &bus,
    );
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::EnableRerun(Some(second.clone())),
        (32, 24),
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
        reap_native_rerun(&mut lifecycle, (32, 24), &stats, &bus);
    }
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::DisableRerun,
        (32, 24),
        &stats,
        &bus,
    );
    while lifecycle.session.is_some() {
        receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("empty session finalization wakes the idle capture owner");
        reap_native_rerun(&mut lifecycle, (32, 24), &stats, &bus);
    }
    for path in [first, second] {
        assert!(path.metadata().unwrap().len() > 0);
        assert!(!PathBuf::from(format!("{}.INCOMPLETE.txt", path.display())).exists());
    }
}

fn sensor_payloads(path: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    let bytes = std::fs::read(path).unwrap();
    mcap::MessageStream::new(&bytes)
        .unwrap()
        .filter_map(|message| {
            let message = message.unwrap();
            matches!(message.channel.topic.as_str(), "/events" | "/triggers")
                .then(|| (message.channel.topic.clone(), message.data.to_vec()))
        })
        .collect()
}

#[test]
fn visualization_sampling_preserves_exact_primary_mcap_events_and_triggers() {
    let directory = tempfile::tempdir().unwrap();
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
    let mut baseline = NativeRecorder::start(&baseline_path, &info, None).unwrap();
    baseline.submit(batch.clone()).unwrap();
    baseline.finish().unwrap();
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
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while stats.lock().unwrap().recording.phase() != wire::RecordingPhase::Recording {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    let mut lifecycle = NativeRerunLifecycle::new(false);
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::EnableRerun(Some(rerun_path.clone())),
        (32, 24),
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
            .unwrap()
            .wait_for_samples(4096, Duration::from_secs(10))
    );
    assert_eq!(
        lifecycle
            .session
            .as_ref()
            .unwrap()
            .snapshot()
            .sampled_events,
        4096
    );
    queue.push_control(RecorderInput::Stop).unwrap();
    queue.push_control(RecorderInput::Shutdown).unwrap();
    queue.close();
    recording.join().unwrap();
    handle_rerun_command(
        &mut lifecycle,
        WorkerCommand::DisableRerun,
        (32, 24),
        &stats,
        &bus,
    );
    finalized(&mut lifecycle, &stats, &bus, &rerun_path);
    assert_eq!(
        sensor_payloads(&recorded_path),
        sensor_payloads(&baseline_path)
    );
    let recording = stats.lock().unwrap().recording.clone();
    assert_eq!(recording.derived.events_written, batch.events.len() as u64);
    assert_eq!(
        recording.derived.triggers_written,
        batch.triggers.len() as u64
    );
}
