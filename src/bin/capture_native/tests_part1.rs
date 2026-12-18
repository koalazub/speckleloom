fn recording_with_lifecycle(lifecycle: RecordingLifecycle) -> RecordingStats {
    let mut recording = RecordingStats::default();
    match lifecycle {
        RecordingLifecycle::Idle => {}
        RecordingLifecycle::Starting => {
            recording.derived.phase = DerivedMcapPhase::Starting;
        }
        RecordingLifecycle::Recording => {
            recording.raw = RawTrialState::active("existing.evt3".into());
            recording.derived.phase = DerivedMcapPhase::Live;
        }
        RecordingLifecycle::Flushing => {
            recording.raw = RawTrialState::Complete {
                path: "existing.evt3".into(),
                bytes_written: 0,
                blocks_admitted: 0,
                blocks_written: 0,
            };
            recording.derived.phase = DerivedMcapPhase::Live;
        }
        RecordingLifecycle::Completed => {
            recording.raw = RawTrialState::Complete {
                path: "existing.evt3".into(),
                bytes_written: 0,
                blocks_admitted: 0,
                blocks_written: 0,
            };
            recording.derived.phase = DerivedMcapPhase::Complete;
        }
        RecordingLifecycle::Failed { outcome } => {
            recording.raw = RawTrialState::Incomplete {
                path: "existing.evt3".into(),
                bytes_written: 0,
                blocks_admitted: 0,
                blocks_written: 0,
                outcome,
                failure: RawFinalizeFailure::new(
                    RawFinalizeFailureKind::IncompleteEvidence,
                    outcome,
                    "raw trial failed",
                ),
            };
        }
    }
    assert_eq!(recording.lifecycle(), lifecycle);
    recording
}

#[test]
fn diagnostics_counters_render_published_coalesced_and_forced_packets() {
    let counters = DiagnosticsCounters {
        requested: 9,
        published: 2,
        coalesced: 6,
        forced: 1,
    };
    assert_eq!(
        counters.render(),
        "diagnostics_requested=9 diagnostics_published=2 diagnostics_coalesced=6 diagnostics_forced=1"
    );
}

#[test]
fn diagnostics_coalescer_bounds_repeated_preview_requests() -> Result<(), OutputClockError> {
    let mut coalescer = DiagnosticsCoalescer::default();
    let start = Instant::now();
    let mut clock = start;
    let mut publications = 0u64;
    for frame in 0..600u64 {
        coalescer.request(clock, DiagnosticsPriority::Coalesced)?;
        while let Some(ticket) = coalescer.take(clock)? {
            coalescer.complete(clock, ticket)?;
            publications += 1;
        }
        clock = start + Duration::from_millis(frame * 8 + 1);
    }
    assert!((20..=40).contains(&publications), "{publications}");
    let counters = coalescer.counters();
    assert_eq!(counters.requested, 600);
    assert_eq!(counters.published, publications);
    assert!(counters.coalesced > 500);
    Ok(())
}

#[test]
fn forced_diagnostics_bypass_the_minimum_interval() -> Result<(), OutputClockError> {
    let mut coalescer = DiagnosticsCoalescer::default();
    let start = Instant::now();
    coalescer.request(start, DiagnosticsPriority::Coalesced)?;
    let initial = coalescer.take(start)?.expect("initial publication");
    coalescer.complete(start, initial)?;
    let early = start + Duration::from_millis(10);
    coalescer.request(early, DiagnosticsPriority::Coalesced)?;
    assert!(coalescer.take(early)?.is_none());
    coalescer.request(early, DiagnosticsPriority::Forced)?;
    let forced = coalescer.take(early)?.expect("forced publication");
    assert!(forced.forced);
    coalescer.complete(early, forced)?;
    let counters = coalescer.counters();
    assert_eq!(counters.published, 2);
    assert_eq!(counters.forced, 1);
    assert_eq!(counters.coalesced, 1);
    Ok(())
}

#[test]
fn request_during_diagnostics_publication_yields_exactly_one_successor(
) -> Result<(), OutputClockError> {
    let mut coalescer = DiagnosticsCoalescer::default();
    let start = Instant::now();
    coalescer.request(start, DiagnosticsPriority::Coalesced)?;
    let initial = coalescer.take(start)?.expect("initial publication");
    let during = start + Duration::from_millis(1);
    for _ in 0..64 {
        coalescer.request(during, DiagnosticsPriority::Coalesced)?;
    }
    coalescer.complete(during, initial)?;
    assert!(coalescer.take(during)?.is_none());
    let after_interval = during + DIAGNOSTICS_MIN_INTERVAL;
    let successor = coalescer
        .take(after_interval)?
        .expect("newer request was lost");
    assert!(!successor.forced);
    coalescer.complete(after_interval, successor)?;
    assert!(coalescer.take(after_interval)?.is_none());
    let counters = coalescer.counters();
    assert_eq!(counters.requested, 65);
    assert_eq!(counters.published, 2);
    assert_eq!(counters.coalesced, 63);
    Ok(())
}

#[test]
fn repeated_preview_requests_publish_one_diagnostics_packet() {
    let bus = OutputBus::default();
    for _ in 0..512 {
        bus.request_diagnostics();
    }
    let pending = bus.diagnostics_counters();
    assert_eq!(pending.requested, 512);
    assert_eq!(pending.published, 0);
    let ticket = match bus.wait_next() {
        Some(OutputItem::Diagnostics(ticket)) => ticket,
        _ => panic!("preview requests did not publish diagnostics"),
    };
    bus.complete_diagnostics(ticket);
    let counters = bus.diagnostics_counters();
    assert_eq!(counters.published, 1);
    assert_eq!(counters.coalesced, 511);
}

#[test]
fn recording_phase_change_forces_diagnostics_publication() {
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = OutputBus::default();
    update_recording_stats(&stats, &bus, |recording| {
        recording.derived.phase = DerivedMcapPhase::Starting;
        recording.path = Some("forced-transition.mcap".into());
    });
    assert_eq!(bus.diagnostics_counters().requested, 1);
    let ticket = match bus.wait_next() {
        Some(OutputItem::Diagnostics(ticket)) => ticket,
        _ => panic!("recording phase change did not publish diagnostics"),
    };
    assert!(ticket.forced);
    bus.complete_diagnostics(ticket);
    let counters = bus.diagnostics_counters();
    assert_eq!(counters.published, 1);
    assert_eq!(counters.forced, 1);
}

#[test]
fn recording_progress_update_does_not_force_diagnostics_publication() {
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = OutputBus::default();
    update_recording_stats(&stats, &bus, |recording| {
        recording.derived.events_written = 4096;
        recording.derived.bytes_written = 8192;
    });
    assert_eq!(bus.diagnostics_counters().requested, 1);
    let Some(OutputItem::Diagnostics(ticket)) = bus.wait_next_timeout(Duration::ZERO) else {
        panic!("coalesced recording progress did not publish diagnostics");
    };
    assert!(!ticket.forced);
    bus.complete_diagnostics(ticket);
}

fn native_rerun_snapshot(generation: u64) -> native_rerun::Snapshot {
    native_rerun::Snapshot {
        generation,
        phase: native_rerun::Phase::Connecting,
        session_kind: native_rerun::SessionKind::Streaming {
            sink: native_rerun::StreamSink::Viewer,
        },
        recording_state: native_rerun::RecordingState::NotRecording,
        sampled_events: 120,
        skipped_batches: 2,
        queue_bytes: 4096,
        error: None,
    }
}

#[test]
fn visualization_idle_snapshot_republishes_nothing() {
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = OutputBus::default();
    let snapshot = native_rerun_snapshot(7);
    update_visualization_snapshot(&stats, &bus, &snapshot);
    assert_eq!(bus.diagnostics_counters().requested, 1);
    update_visualization_snapshot(&stats, &bus, &snapshot);
    assert_eq!(bus.diagnostics_counters().requested, 1);
}

#[test]
fn visualization_snapshot_progress_requests_one_publication() {
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = OutputBus::default();
    let snapshot = native_rerun_snapshot(7);
    update_visualization_snapshot(&stats, &bus, &snapshot);
    let ticket = match bus.wait_next() {
        Some(OutputItem::Diagnostics(ticket)) => ticket,
        _ => panic!("initial visualization snapshot did not publish diagnostics"),
    };
    bus.complete_diagnostics(ticket);
    let mut advanced = snapshot.clone();
    advanced.sampled_events += 32;
    advanced.skipped_batches += 1;
    advanced.queue_bytes = 2048;
    update_visualization_snapshot(&stats, &bus, &advanced);
    assert_eq!(bus.diagnostics_counters().requested, 2);
    match bus.wait_next_timeout(Duration::from_millis(1)) {
        Some(OutputItem::Diagnostics(ticket)) => {
            assert!(!ticket.forced);
            bus.complete_diagnostics(ticket);
        }
        Some(OutputItem::Packet(_)) => panic!("unexpected packet after visualization progress"),
        None => {}
    }
}

#[test]
fn idle_native_rerun_lifecycle_publishes_nothing() {
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    let bus = OutputBus::default();
    let mut lifecycle = NativeRerunLifecycle::new(ViewerDeployment::Headless);
    lifecycle.poll(SensorGeometry::new(640, 480).unwrap(), &stats, &bus);
    assert_eq!(bus.diagnostics_counters().requested, 0);
}

fn unavailable_recording_start(path: PathBuf) -> RecorderInput {
    RecorderInput::Start(
        path,
        recording_configuration_snapshot(
            None,
            None,
            HotPixelRecordingEvidence::Unavailable("no_completed_baseline"),
        )
        .expect("explicit unavailable recording snapshot"),
    )
}

const NO_HOT_PIXEL_EVIDENCE: HotPixelRecordingEvidence<'static> =
    HotPixelRecordingEvidence::Unavailable("no_completed_baseline");

const ALTERNATE_TEST_PIXEL_MASK_PROFILE: PixelMaskProfile = PixelMaskProfile {
    sensor_width: 320,
    sensor_height: 240,
    maximum_entries: 32,
    code_bits: 17,
    word_count: 9,
    word_bits: 64,
    encoding: PixelMaskEncoding::RowMajorCode { index_offset: 1 },
};
const ALTERNATE_TEST_DETECTION_PROFILE: HotPixelDetectionProfile = HotPixelDetectionProfile {
    median_multiplier: 25,
    minimum_events: 2,
    candidate_limit: 5,
    baseline_window: Duration::from_secs(2),
};

fn hot_pixel_evidence_fixture() -> HotPixelBaselineEvidence {
    let mut pixel_mask = vec![0_u64; ALTERNATE_TEST_PIXEL_MASK_PROFILE.word_count];
    ALTERNATE_TEST_PIXEL_MASK_PROFILE
        .place_pixel(&mut pixel_mask, 0, 3, 2)
        .unwrap();
    ALTERNATE_TEST_PIXEL_MASK_PROFILE
        .place_pixel(&mut pixel_mask, 1, 4, 1)
        .unwrap();
    HotPixelBaselineEvidence {
        status: NativeHotPixelStatus::Completed,
        generation: 7,
        mask_profile: ALTERNATE_TEST_PIXEL_MASK_PROFILE,
        detection_profile: ALTERNATE_TEST_DETECTION_PROFILE,
        sensor_width: ALTERNATE_TEST_PIXEL_MASK_PROFILE.sensor_width,
        sensor_height: ALTERNATE_TEST_PIXEL_MASK_PROFILE.sensor_height,
        start_sensor_time_us: 0,
        end_sensor_time_us: 2_000_000,
        window_duration_us: 2_000_000,
        sampled_event_count: 5_000,
        median_rate_hz: 2.5,
        threshold_rate_hz: 250.0,
        candidate_count: 2,
        overflow_count: 3,
        pixel_mask,
        candidates: vec![
            HotPixelCandidate {
                x: 3,
                y: 2,
                event_count: 1_200,
                rate_hz: 600.0,
            },
            HotPixelCandidate {
                x: 4,
                y: 1,
                event_count: 42,
                rate_hz: 21.0,
            },
        ],
    }
}

struct ScratchDirectory(PathBuf);

impl ScratchDirectory {
    fn new() -> Self {
        let root = PathBuf::from(env::var_os("TMPDIR").expect("scratch TMPDIR"));
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after Unix epoch")
            .as_nanos();
        let path = root.join(format!(
            "capture-native-recorder-overflow-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir(&path).expect("create isolated recorder test directory");
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for ScratchDirectory {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("could not remove recorder test directory: {error}");
        }
    }
}

fn oversized_for_queue_batch(sensor_clock_us: u64) -> Arc<NativeBatch> {
    Arc::new(NativeBatch {
        events: vec![
            native_stream_types::NativeEvent {
                t_us: sensor_clock_us,
                x: 1,
                y: 1,
                on: true,
            };
            MAX_NATIVE_BATCH_EVENTS
        ],
        triggers: Vec::new(),
        sensor_clock_us,
        received_at: Instant::now(),
        health: None,
    })
}

fn packet_envelope(packet: &[u8]) -> wire::Envelope<'_> {
    wire::size_prefixed_root_as_envelope_with_opts(
        &flatbuffers::VerifierOptions::default(),
        packet,
    )
    .expect("valid size-prefixed packet")
}

#[test]
fn native_diagnostics_keep_unavailable_drop_count_separate_from_measured_zero() {
    for (dropped_packets, expected_available) in
        [(None, false), (Some(0), true), (Some(9), true)]
    {
        let mut stats = StreamStats::default();
        let batch = NativeBatch {
            events: Vec::new(),
            triggers: Vec::new(),
            sensor_clock_us: 10,
            received_at: Instant::now(),
            health: Some(native_stream_types::NativeDriverHealth {
                backlog_packets: 7,
                dropped_packets,
                delivery_latency_ms: 13.5,
            }),
        };
        record_batch_stats(&mut stats, &batch);
        let packet = diagnostics_packet(&stats, 0, 1, 1).unwrap();
        let diagnostics = packet_envelope(&packet)
            .payload_as_diagnostics()
            .expect("diagnostics payload");
        let acquisition = diagnostics.acquisition().expect("acquisition diagnostics");

        assert!(acquisition.driver_status_available());
        assert_eq!(acquisition.backlog(), 7);
        assert_eq!(acquisition.dropped_packets_available(), expected_available);
        assert_eq!(acquisition.dropped_packets(), dropped_packets.unwrap_or(0));
        assert_eq!(acquisition.delivery_latency_ms(), 13.5);
    }
}

#[test]
fn reopen_reset_keeps_capture_totals_and_resets_session_clock_health() {
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    {
        let mut snapshot = stats.lock().unwrap();
        snapshot.acquisition.total_events = 19;
        snapshot.acquisition.session_events = 19;
        snapshot.acquisition.first_sensor_clock_us = Some(100);
        snapshot.acquisition.sensor_clock_us = 200;
        snapshot.acquisition.backlog = 4;
        snapshot.acquisition.driver_status_available = true;
    }

    reset_acquisition_stats_for_reopen(&stats);

    let snapshot = stats.lock().unwrap();
    assert_eq!(snapshot.acquisition.total_events, 19);
    assert_eq!(snapshot.acquisition.session_events, 0);
    assert_eq!(snapshot.acquisition.first_sensor_clock_us, None);
    assert_eq!(snapshot.acquisition.sensor_clock_us, 0);
    assert!(!snapshot.acquisition.driver_status_available);
    assert_eq!(snapshot.recording.phase(), wire::RecordingPhase::Idle);
}

fn rate_test_batch(start_us: u64, span_us: u64, count: u64) -> NativeBatch {
    let events = (0..count)
        .map(|index| {
            let offset = if count <= 1 {
                0
            } else {
                index * span_us.saturating_sub(1) / (count - 1)
            };
            native_stream_types::NativeEvent {
                t_us: start_us + offset,
                x: 1,
                y: 1,
                on: index % 2 == 0,
            }
        })
        .collect();
    NativeBatch {
        events,
        triggers: Vec::new(),
        sensor_clock_us: start_us + span_us,
        received_at: Instant::now(),
        health: None,
    }
}

fn empty_rate_batch(sensor_clock_us: u64) -> NativeBatch {
    NativeBatch {
        events: Vec::new(),
        triggers: Vec::new(),
        sensor_clock_us,
        received_at: Instant::now(),
        health: None,
    }
}

#[test]
fn steady_rate_after_large_initial_batch_stays_at_window_rate() {
    let mut stats = StreamStats::default();
    record_batch_stats(&mut stats, &rate_test_batch(0, 200_000, 10_000));
    let mut expected_total = 10_000u64;
    for batch_index in 1..=60u64 {
        record_batch_stats(
            &mut stats,
            &rate_test_batch(batch_index * 200_000, 200_000, 5_000),
        );
        expected_total = expected_total.saturating_add(5_000);
    }
    assert_eq!(stats.acquisition.total_events, expected_total);
    assert_eq!(stats.acquisition.session_events, expected_total);
    assert!((stats.acquisition.total_rate_hz - 25_000.0).abs() < 1.0);
    assert!((stats.acquisition.positive_rate_hz - 12_500.0).abs() < 1.0);
    assert!((stats.acquisition.negative_rate_hz - 12_500.0).abs() < 1.0);
    let window = stats
        .acquisition
        .rate_window
        .snapshot()
        .expect("representative window");
    assert_eq!(window.total_events, 245_000);
    assert_eq!(window.buckets.len(), EVENT_RATE_BUCKET_COUNT);
    assert!(window.buckets.len() <= capture_protocol_core::MAX_REPRESENTATIVE_WINDOW_BUCKETS);
    assert!(window.window_duration_us <= EVENT_RATE_WINDOW_US);
    assert_eq!(
        window.total_events,
        window
            .buckets
            .iter()
            .map(|bucket| bucket.events)
            .sum::<u64>()
    );
    assert_eq!(
        window.total_events,
        window.positive_events + window.negative_events
    );
}

#[test]
fn representative_window_snapshot_keeps_fixed_bucket_history() {
    let mut stats = StreamStats::default();
    for batch_index in 0..120u64 {
        record_batch_stats(
            &mut stats,
            &rate_test_batch(batch_index * 200_000, 200_000, 5_000),
        );
    }
    let window = stats
        .acquisition
        .rate_window
        .snapshot()
        .expect("representative window");
    assert_eq!(window.bucket_duration_us, EVENT_RATE_BUCKET_US);
    assert_eq!(window.buckets.len(), EVENT_RATE_BUCKET_COUNT);
    assert_eq!(window.window_duration_us, 9_800_000);
    assert_eq!(window.total_events, 245_000);
    assert_eq!(window.positive_events, 122_500);
    assert_eq!(window.negative_events, 122_500);
    assert!((window.total_rate_hz - 25_000.0).abs() < 1.0);
    assert_eq!(window.buckets.first().unwrap().start_us, 14_200_000);
    assert_eq!(window.buckets.last().unwrap().start_us, 24_000_000);
}

#[test]
fn diagnostics_packet_exposes_representative_window() {
    let mut stats = StreamStats::default();
    record_batch_stats(&mut stats, &rate_test_batch(0, 200_000, 5_000));
    let packet = diagnostics_packet(&stats, 0, 3, 9).unwrap();
    let envelope = packet_envelope(&packet);
    let diagnostics = envelope
        .payload_as_diagnostics()
        .expect("diagnostics payload");
    let acquisition = diagnostics.acquisition().expect("acquisition diagnostics");
    let window = acquisition
        .representative_window()
        .expect("representative window");
    assert_eq!(window.bucket_duration_us(), EVENT_RATE_BUCKET_US);
    assert_eq!(window.total_events(), 5_000);
    let bucket_count = window.buckets().map_or(0, |buckets| buckets.len());
    assert!(bucket_count > 0);
    assert!(bucket_count <= EVENT_RATE_BUCKET_COUNT);
    assert!(bucket_count <= capture_protocol_core::MAX_REPRESENTATIVE_WINDOW_BUCKETS);
}

#[test]
fn windowed_rate_is_stable_near_1_5e12_sensor_clock() {
    let base_us = 1_500_000_000_000u64;
    let mut stats = StreamStats::default();
    for batch_index in 0..60u64 {
        record_batch_stats(
            &mut stats,
            &rate_test_batch(base_us + batch_index * 10_000, 10_000, 250),
        );
    }
    assert_eq!(stats.acquisition.total_events, 15_000);
    assert!((stats.acquisition.total_rate_hz - 25_000.0).abs() < 1.0);
    assert!((stats.acquisition.positive_rate_hz - 12_500.0).abs() < 1.0);
    assert!((stats.acquisition.negative_rate_hz - 12_500.0).abs() < 1.0);
    let window = stats
        .acquisition
        .rate_window
        .snapshot()
        .expect("representative window");
    assert!(window.buckets.len() <= EVENT_RATE_BUCKET_COUNT);
    assert!(window.buckets.len() <= capture_protocol_core::MAX_REPRESENTATIVE_WINDOW_BUCKETS);
}

#[test]
fn idle_sensor_time_decays_then_clears_rate_window() {
    let mut stats = StreamStats::default();
    record_batch_stats(&mut stats, &rate_test_batch(0, 10_000, 250));
    assert!((stats.acquisition.total_rate_hz - 25_000.0).abs() < 1.0);
    record_batch_stats(&mut stats, &empty_rate_batch(5_000_000));
    let decayed = stats.acquisition.total_rate_hz;
    assert!(decayed > 0.0 && decayed < 25_000.0, "{decayed}");
    record_batch_stats(&mut stats, &empty_rate_batch(15_000_000));
    assert_eq!(stats.acquisition.total_rate_hz, 0.0);
    assert_eq!(stats.acquisition.positive_rate_hz, 0.0);
    assert_eq!(stats.acquisition.negative_rate_hz, 0.0);
    assert_eq!(stats.acquisition.total_events, 250);
    assert_eq!(stats.acquisition.session_events, 250);
    let window = stats
        .acquisition
        .rate_window
        .snapshot()
        .expect("cleared window");
    assert_eq!(window.total_events, 0);
    assert_eq!(window.window_duration_us, 0);
    assert_eq!(window.buckets.len(), EVENT_RATE_BUCKET_COUNT);
}

#[test]
fn reopen_reset_clears_rate_window_without_dropping_totals() {
    let stats = Arc::new(Mutex::new(StreamStats::default()));
    {
        let mut snapshot = stats.lock().unwrap();
        record_batch_stats(&mut snapshot, &rate_test_batch(0, 10_000, 250));
        assert!(snapshot.acquisition.total_rate_hz > 0.0);
    }
    reset_acquisition_stats_for_reopen(&stats);
    let snapshot = stats.lock().unwrap();
    assert_eq!(snapshot.acquisition.rate_window, EventRateWindow::default());
    assert_eq!(snapshot.acquisition.total_rate_hz, 0.0);
    assert_eq!(snapshot.acquisition.positive_rate_hz, 0.0);
    assert_eq!(snapshot.acquisition.negative_rate_hz, 0.0);
    assert_eq!(snapshot.acquisition.total_events, 250);
    assert_eq!(snapshot.acquisition.session_events, 0);
}

fn configuration_state_fixture() -> configuration::ConfigurationState {
    let sensor = configuration::DeviceSensorConfiguration::default();
    configuration::ConfigurationState {
        session_generation: 73,
        request_id: 1,
        requested: sensor.clone(),
        current: Some(sensor.clone()),
        current_origin: wire::ValueOrigin::ApplicationShadow,
        applied: Some(sensor),
        applied_origin: wire::ValueOrigin::ApplicationShadow,
        apply_status: wire::ApplyStatus::AppliedUnverified,
        readback_mode: wire::ReadbackMode::Unavailable,
        acknowledged_request_id: 1,
        transport: native_configuration::native_transport_options(),
        visualization: configuration::VisualizationSettings::default(),
        recording: configuration::RecordingState {
            phase: wire::RecordingPhase::Idle,
            output_path: None,
            session_generation: 73,
            sensor_configuration_policy: wire::SensorConfigurationPolicy::FreezeDuringRecording,
        },
        error: None,
    }
}
