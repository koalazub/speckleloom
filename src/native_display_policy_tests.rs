use super::*;
use std::time::Duration;

use capture_protocol_core::wire;
use native_acquisition::{DisplayObjective, DisplayPolicy, DisplayReason, PolicyProvenance};
use sha2::Digest;

#[test]
fn native_display_diagnostics_stay_absent_until_applied_and_preserve_missing_statistics() {
    let mut stats = crate::StreamStats::default();
    let absent = crate::output::diagnostics_packet(&stats, 0, 1, 1).unwrap();
    assert!(
        wire::size_prefixed_root_as_envelope(&absent)
            .unwrap()
            .payload_as_diagnostics()
            .unwrap()
            .preview()
            .unwrap()
            .display_adjustment()
            .is_none()
    );
    for mode in [wire::DisplayMode::Manual, wire::DisplayMode::Automatic] {
        let settings = VisualizationSettings {
            display_mode: mode,
            ..Default::default()
        };
        let controller = AutomaticDisplayController::new(settings.clone()).unwrap();
        stats.preview.applied_settings = Some(settings);
        stats.preview.display_policy = Some(controller.applied());
        let packet = crate::output::diagnostics_packet(&stats, 0, 1, 1).unwrap();
        let preview = wire::size_prefixed_root_as_envelope(&packet)
            .unwrap()
            .payload_as_diagnostics()
            .unwrap()
            .preview()
            .unwrap();
        let diagnostic = preview.display_adjustment().unwrap();
        assert_eq!(diagnostic.mode(), mode);
        assert_eq!(diagnostic.applied_accumulation_ms(), 50);
        assert_eq!(diagnostic.observed_batches(), Some(0));
        assert_eq!(diagnostic.median_events_per_us(), None);
        assert_eq!(
            diagnostic.reason(),
            if mode == wire::DisplayMode::Manual {
                wire::DisplayAdjustmentReason::Manual
            } else {
                wire::DisplayAdjustmentReason::AwaitingStatistics
            }
        );
        assert_eq!(
            diagnostic.provenance(),
            if mode == wire::DisplayMode::Manual {
                wire::DisplayAdjustmentProvenance::ManualRequest
            } else {
                wire::DisplayAdjustmentProvenance::ApplicationPolicy
            }
        );
    }
}
use native_stream_types::{NativeEvent, NativeTrigger};
use std::{
    fs,
    sync::{Arc, Mutex, mpsc},
    thread,
};

const UPDATE_LIMIT: usize = 4;
const UPDATE_SPAN_US: u64 = 100_000;
const UPDATE_SPAN: Duration = Duration::from_micros(UPDATE_SPAN_US);

fn settings(preset: wire::DisplayPreset, accumulation_ms: u32) -> VisualizationSettings {
    VisualizationSettings {
        display_mode: wire::DisplayMode::Automatic,
        display_preset: preset,
        accumulation_ms,
        ..Default::default()
    }
}

fn batch(count: usize, start_us: u64, span_us: u64) -> NativeBatch {
    NativeBatch {
        events: (0..count)
            .map(|index| NativeEvent {
                t_us: start_us
                    + ((index as u128 * span_us as u128) / count.saturating_sub(1).max(1) as u128)
                        as u64,
                x: (index % 8) as u16,
                y: (index / 8 % 8) as u16,
                on: index % 2 == 0,
            })
            .collect(),
        triggers: vec![
            NativeTrigger {
                t_us: start_us,
                id: 2,
                rising: true,
            },
            NativeTrigger {
                t_us: start_us + span_us,
                id: 2,
                rising: false,
            },
        ],
        sensor_clock_us: start_us + span_us,
        received_at: Instant::now(),
        health: None,
    }
}

#[test]
fn native_display_dense_and_sparse_batches_obey_each_typed_policy() {
    for (preset, minimum, maximum, target) in [
        (wire::DisplayPreset::Balanced, 5, 500, 5_000),
        (wire::DisplayPreset::Detail, 5, 250, 2_500),
        (wire::DisplayPreset::Context, 10, 1_000, 7_500),
    ] {
        let policy = DisplayPolicy::for_preset(preset).unwrap();
        assert_eq!(
            policy.objective,
            DisplayObjective::TargetEventsPerWindow(target)
        );
        assert_eq!(
            policy.bounds.provenance,
            PolicyProvenance::ApplicationPolicy
        );
        for (count, expected, reason) in [
            (100_001, minimum, DisplayReason::MinimumWindow),
            (2, maximum, DisplayReason::MaximumWindow),
        ] {
            let mut controller = AutomaticDisplayController::new(settings(preset, 50)).unwrap();
            let input = batch(count, 0, 1_000);
            let result = controller.observe(&input, Instant::now()).unwrap();
            assert_eq!(result.accumulation_ms, expected);
            assert_eq!(result.reason(), reason);
            assert_eq!(result.provenance(), PolicyProvenance::EventBatchSensorClock);
            assert_eq!(result.observed_batches(), 1);
        }
    }
}

#[test]
fn native_display_missing_single_and_tied_timestamps_do_not_invent_rates() {
    let mut controller =
        AutomaticDisplayController::new(settings(wire::DisplayPreset::Balanced, 50)).unwrap();
    for input in [
        batch(0, 0, 0),
        batch(1, 1_000, 0),
        batch(200, 2_000, 0),
        batch(0, 9_000_000, 0),
    ] {
        assert!(controller.observe(&input, Instant::now()).is_none());
    }
    assert_eq!(
        controller.applied().reason(),
        DisplayReason::AwaitingStatistics
    );
    assert_eq!(controller.applied().accumulation_ms, 50);
    let mut invalid = batch(2, 10_000_000, 1_000);
    invalid.sensor_clock_us = 10_000_000;
    assert!(controller.observe(&invalid, Instant::now()).is_none());
    invalid.events.swap(0, 1);
    assert!(controller.observe(&invalid, Instant::now()).is_none());
    assert_eq!(
        controller.applied().reason(),
        DisplayReason::AwaitingStatistics
    );
}

#[test]
fn native_display_gaps_and_large_sensor_epochs_use_only_intra_batch_span() {
    let now = Instant::now();
    for start in [0, 9_000_000, u64::MAX - 1_000] {
        let mut controller =
            AutomaticDisplayController::new(settings(wire::DisplayPreset::Balanced, 50)).unwrap();
        let result = controller
            .observe(&batch(1_001, start, 1_000), now)
            .unwrap();
        assert_eq!(result.accumulation_ms, 5);
        assert_eq!(result.median_events_per_us(), Some(1.001));
    }
    let mut controller =
        AutomaticDisplayController::new(settings(wire::DisplayPreset::Balanced, 50)).unwrap();
    controller.observe(&batch(1_001, 0, 1_000), now).unwrap();
    assert!(
        controller
            .observe(&batch(1_001, 9_000_000, 1_000), now + UPDATE_SPAN)
            .is_none()
    );
}

#[test]
fn native_display_median_history_resists_outliers_and_retains_only_nine_samples() {
    let now = Instant::now();
    let mut controller =
        AutomaticDisplayController::new(settings(wire::DisplayPreset::Balanced, 50)).unwrap();
    for index in 0..100 {
        let count = if index == 99 { 2 } else { 1_000 };
        controller.observe(
            &batch(count, index * 20_000, 1_000),
            now + Duration::from_millis(index * 20),
        );
    }
    controller.observe(
        &batch(1_001, 2_000_000, 1_000),
        now + Duration::from_secs(30),
    );
    assert_eq!(controller.applied().accumulation_ms, 5);
}

#[test]
fn native_display_even_median_and_bankers_rounding_match_policy() {
    let now = Instant::now();
    let mut controller =
        AutomaticDisplayController::new(settings(wire::DisplayPreset::Balanced, 50)).unwrap();
    controller.observe(&batch(50, 0, 1_000), now).unwrap();
    let result = controller
        .observe(&batch(150, 2_000, 1_000), now + Duration::from_millis(1))
        .unwrap();
    assert_eq!(result.median_events_per_us(), Some(0.1));
    assert_eq!(result.accumulation_ms, 50);
    for (span, expected) in [(7_500, 5), (12_500, 15)] {
        let mut controller =
            AutomaticDisplayController::new(settings(wire::DisplayPreset::Balanced, 50)).unwrap();
        assert_eq!(
            controller
                .observe(&batch(5_000, 0, span), now)
                .unwrap()
                .accumulation_ms,
            expected
        );
    }
}

#[test]
fn native_display_hysteresis_and_out_of_bounds_correction_are_distinct() {
    let now = Instant::now();
    let mut controller =
        AutomaticDisplayController::new(settings(wire::DisplayPreset::Balanced, 50)).unwrap();
    assert!(controller.observe(&batch(100, 0, 1_100), now).is_none());
    assert_eq!(controller.applied().accumulation_ms, 50);
    let mut fractional_deadband =
        AutomaticDisplayController::new(settings(wire::DisplayPreset::Balanced, 24)).unwrap();
    assert!(
        fractional_deadband
            .observe(&batch(250, 0, 1_000), now)
            .is_none()
    );
    for (seed, count, expected) in [(1, 100_000, 5), (501, 2, 500)] {
        let mut controller =
            AutomaticDisplayController::new(settings(wire::DisplayPreset::Balanced, seed)).unwrap();
        assert_eq!(
            controller
                .observe(&batch(count, 0, 1_000), now)
                .unwrap()
                .accumulation_ms,
            expected
        );
    }
}

#[test]
fn native_display_sensor_and_host_budgets_both_limit_rapid_changes() {
    let now = Instant::now();
    for advance_sensor in [false, true] {
        let mut controller =
            AutomaticDisplayController::new(settings(wire::DisplayPreset::Balanced, 50)).unwrap();
        let mut changes = 0;
        for index in 0..90 {
            let start = if advance_sensor {
                index * UPDATE_SPAN_US
            } else {
                index * 1_000
            };
            let host = if advance_sensor {
                now
            } else {
                now + Duration::from_millis(index * 100)
            };
            let count = if index / 9 % 2 == 0 { 1_001 } else { 2 };
            if controller
                .observe(&batch(count, start, 500), host)
                .is_some()
            {
                changes += 1;
            }
        }
        assert_eq!(changes, UPDATE_LIMIT);
        let current = controller.applied().accumulation_ms;
        for index in 0..9 {
            controller.observe(
                &batch(
                    if current == 5 { 2 } else { 1_001 },
                    10_000_000 + index * 1_000,
                    500,
                ),
                now + Duration::from_secs(20),
            );
        }
        assert_ne!(controller.applied().accumulation_ms, current);
    }
}

#[test]
fn native_display_clock_regression_resets_history_without_bypassing_host_budget() {
    let now = Instant::now();
    let mut controller =
        AutomaticDisplayController::new(settings(wire::DisplayPreset::Balanced, 50)).unwrap();
    for index in 0..UPDATE_LIMIT {
        let count = if index % 2 == 0 { 1_001 } else { 2 };
        let result = controller
            .observe(&batch(count, 100_000 - index as u64 * 2_000, 1_000), now)
            .unwrap();
        assert_eq!(result.observed_batches(), 1);
    }
    assert!(controller.observe(&batch(1_001, 0, 1_000), now).is_none());
    let applied = controller
        .observe(&batch(1_001, 2_000, 1_000), now + UPDATE_SPAN)
        .unwrap();
    assert_eq!(applied.accumulation_ms, 5);
}

#[test]
fn native_display_manual_override_and_new_source_discard_policy_history() {
    let now = Instant::now();
    let mut controller =
        AutomaticDisplayController::new(settings(wire::DisplayPreset::Context, 50)).unwrap();
    assert_eq!(
        controller
            .observe(&batch(2, 0, 1_000), now)
            .unwrap()
            .accumulation_ms,
        1_000
    );
    let manual = VisualizationSettings {
        accumulation_ms: 25,
        ..Default::default()
    };
    controller = AutomaticDisplayController::new(manual.clone()).unwrap();
    assert!(controller.observe(&batch(2, 2_000, 1_000), now).is_none());
    assert_eq!(controller.applied().accumulation_ms, 25);
    assert_eq!(controller.applied().reason(), DisplayReason::Manual);
    assert_eq!(
        controller.applied().provenance(),
        PolicyProvenance::ManualRequest
    );
    controller =
        AutomaticDisplayController::new(settings(wire::DisplayPreset::Detail, 25)).unwrap();
    assert_eq!(
        controller
            .observe(&batch(2, 0, 1_000), now)
            .unwrap()
            .accumulation_ms,
        250
    );
    let invalid = VisualizationSettings {
        accumulation_ms: 0,
        ..manual
    };
    assert!(AutomaticDisplayController::new(invalid).is_err());
    assert_eq!(controller.applied().accumulation_ms, 250);
    controller = AutomaticDisplayController::new(VisualizationSettings::default()).unwrap();
    assert_eq!(controller.applied().accumulation_ms, 50);
    assert_eq!(controller.applied().reason(), DisplayReason::Manual);
    assert!(controller.observe(&batch(1_001, 0, 1_000), now).is_none());
}

fn configuration_state() -> crate::configuration::ConfigurationState {
    let sensor = crate::configuration::DeviceSensorConfiguration::default();
    crate::configuration::ConfigurationState {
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
        transport: crate::native_configuration::native_transport_options(),
        visualization: settings(wire::DisplayPreset::Balanced, 50),
        recording: crate::configuration::RecordingState {
            phase: wire::RecordingPhase::Idle,
            output_path: None,
            session_generation: 73,
            sensor_configuration_policy: wire::SensorConfigurationPolicy::FreezeDuringRecording,
        },
        error: None,
    }
}

struct PreviewHarness {
    input: Arc<crate::preview::LatestSlot<crate::preview::PreviewInput>>,
    stats: Arc<Mutex<crate::StreamStats>>,
    bus: Arc<crate::OutputBus>,
    wake: mpsc::Receiver<()>,
    worker: Option<thread::JoinHandle<()>>,
}

impl PreviewHarness {
    fn new() -> Self {
        let input = Arc::new(crate::preview::LatestSlot::new());
        let stats = Arc::new(Mutex::new(crate::StreamStats::default()));
        let bus = Arc::new(crate::OutputBus::default());
        let (sender, wake) = mpsc::sync_channel(16);
        bus.set_wake(Arc::new(move || match sender.try_send(()) {
            Ok(()) => {}
            Err(std::sync::mpsc::TrySendError::Full(())) => {}
            Err(std::sync::mpsc::TrySendError::Disconnected(())) => {}
        }));
        let worker = {
            let input = Arc::clone(&input);
            let stats = Arc::clone(&stats);
            let bus = Arc::clone(&bus);
            thread::spawn(move || {
                crate::preview::preview_worker(
                    input,
                    native_stream_types::SensorGeometry::new(8, 8).unwrap(),
                    50,
                    120,
                    stats,
                    bus,
                )
            })
        };
        Self {
            input,
            stats,
            bus,
            wake,
            worker: Some(worker),
        }
    }

    fn wait_frame(&self) {
        loop {
            match self.bus.wait_next().expect("preview output") {
                crate::output::OutputItem::Packet(packet) => {
                    let envelope = wire::size_prefixed_root_as_envelope(&packet).unwrap();
                    assert_ne!(envelope.payload_type(), wire::Payload::SessionError);
                    if envelope.payload_type() == wire::Payload::Frame {
                        return;
                    }
                }
                crate::output::OutputItem::Diagnostics(_) => {}
            }
        }
    }

    fn apply(&self, settings: &crate::preview::PreviewSettings) {
        crate::preview::update_preview_slot(&self.input, &self.stats, &self.bus, settings, None);
        while self.stats.lock().unwrap().preview.applied_generation != settings.generation {
            self.wake
                .recv_timeout(Duration::from_secs(5))
                .expect("applied settings wake owner");
        }
    }
}

impl Drop for PreviewHarness {
    fn drop(&mut self) {
        self.input.close();
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap();
        }
    }
}

#[test]
fn native_display_production_preview_ack_manual_rollback_and_recording_conservation() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("synthetic-display-policy.mcap");
    let harness = PreviewHarness::new();
    let queue = Arc::new(crate::RecorderQueue::new());
    let mut original = configuration_state();
    original.visualization.display_mode = wire::DisplayMode::Manual;
    let mut requested = original.clone();
    requested.request_id += 1;
    requested.visualization.display_mode = wire::DisplayMode::Automatic;
    let mut pending = Some(crate::camera_configuration::PendingDisplayConfiguration {
        generation: 1,
        requested: requested.clone(),
        previous: original.clone(),
    });
    let mut current = Some(crate::native_configuration::pending_state(
        requested.clone(),
        &original,
    ));
    let mut preview_settings = crate::preview::PreviewSettings {
        accumulation_ms: 50,
        target_fps: 120,
        paused: false,
        generation: 1,
        display_mode: wire::DisplayMode::Automatic,
        display_preset: wire::DisplayPreset::Balanced,
    };
    let mut recording_requested = false;
    let mut diagnostic_clock = 0;
    let mut hot_pixel = Some(
        native_camera::HotPixelDetector::new(native_stream_types::EVK4_HOT_PIXEL_PROFILE).unwrap(),
    );
    let first = Arc::new(batch(1_001, 0, 1_000));
    crate::acquisition::CameraReadRouter {
        stats: &harness.stats,
        bus: &harness.bus,
        preview_slot: &harness.input,
        preview_settings: &preview_settings,
        rerun: None,
        recorder_queue: &queue,
        recording_requested: &mut recording_requested,
        last_diagnostic_clock_us: &mut diagnostic_clock,
        hot_pixel: &mut hot_pixel,
    }
    .route(Ok(native_camera::NativeCameraRead::Batch(first)))
    .unwrap();
    harness.wait_frame();
    assert!(!path.exists());
    assert_eq!(queue.pending_bytes(), 0);
    crate::camera_configuration::reconcile_display_configuration(
        &mut pending,
        &mut current,
        &harness.stats,
        &harness.bus,
    )
    .unwrap();
    assert!(pending.is_none());
    let state = current.as_ref().unwrap();
    assert_eq!(state.visualization.accumulation_ms, 50);
    assert_eq!(state.acknowledged_request_id, 2);
    assert_eq!(state.current, original.current);
    assert_eq!(state.readback_mode, wire::ReadbackMode::Unavailable);
    {
        let stats = harness.stats.lock().unwrap();
        assert_eq!(stats.preview.accumulation_ms, 5);
        let packet = crate::output::diagnostics_packet(&stats, 0, 1, 1).unwrap();
        let envelope = wire::size_prefixed_root_as_envelope(&packet).unwrap();
        assert_eq!(
            envelope
                .payload_as_diagnostics()
                .unwrap()
                .preview()
                .unwrap()
                .accumulation_ms(),
            5
        );
        assert_eq!(
            stats.preview.display_policy.unwrap().reason(),
            DisplayReason::MinimumWindow
        );
        let adjustment = envelope
            .payload_as_diagnostics()
            .unwrap()
            .preview()
            .unwrap()
            .display_adjustment()
            .unwrap();
        assert_eq!(adjustment.applied_accumulation_ms(), 5);
        assert_eq!(adjustment.mode(), wire::DisplayMode::Automatic);
        assert_eq!(adjustment.preset(), wire::DisplayPreset::Balanced);
        assert_eq!(
            adjustment.reason(),
            wire::DisplayAdjustmentReason::MinimumWindow
        );
        assert_eq!(
            adjustment.provenance(),
            wire::DisplayAdjustmentProvenance::EventBatchSensorClock
        );
        assert_eq!(adjustment.observed_batches(), Some(1));
        assert_eq!(adjustment.median_events_per_us(), Some(1.001));
    }
    crate::recorder_worker::queue_recording_start(
        &queue,
        &path,
        &None,
        current.as_ref(),
        None,
        false,
    )
    .unwrap();
    let frozen = {
        let state = queue.state.lock().unwrap();
        let crate::RecorderInput::Start(_, configuration) =
            state.core.front().expect("start snapshot")
        else {
            panic!("start snapshot");
        };
        configuration.attachments[0].2.clone()
    };
    let mut recording_requested = true;
    let batches = [
        Arc::new(batch(2, 2_000, 1_000)),
        Arc::new(batch(1_001, 4_000, 1_000)),
        Arc::new(batch(2, 6_000, 1_000)),
    ];
    let mut hot_pixel = Some(
        native_camera::HotPixelDetector::new(native_stream_types::EVK4_HOT_PIXEL_PROFILE).unwrap(),
    );
    for (index, batch) in batches.iter().enumerate() {
        if index == 1 {
            preview_settings.display_mode = wire::DisplayMode::Manual;
            preview_settings.accumulation_ms = 25;
            preview_settings.generation += 1;
            let previous = current.clone().unwrap();
            let mut requested = previous.clone();
            requested.request_id += 1;
            requested.visualization = preview_settings.visualization();
            pending = Some(crate::camera_configuration::PendingDisplayConfiguration {
                generation: preview_settings.generation,
                requested,
                previous,
            });
            harness.apply(&preview_settings);
            crate::camera_configuration::reconcile_display_configuration(
                &mut pending,
                &mut current,
                &harness.stats,
                &harness.bus,
            )
            .unwrap();
            assert!(pending.is_none());
        }
        if index == 2 {
            preview_settings.paused = true;
            preview_settings.generation += 1;
            harness.apply(&preview_settings);
        }
        crate::acquisition::CameraReadRouter {
            stats: &harness.stats,
            bus: &harness.bus,
            preview_slot: &harness.input,
            preview_settings: &preview_settings,
            rerun: None,
            recorder_queue: &queue,
            recording_requested: &mut recording_requested,
            last_diagnostic_clock_us: &mut diagnostic_clock,
            hot_pixel: &mut hot_pixel,
        }
        .route(Ok(native_camera::NativeCameraRead::Batch(Arc::clone(
            batch,
        ))))
        .unwrap();
        if !preview_settings.paused {
            harness.wait_frame();
        }
        let queued = queue.state.lock().unwrap();
        let crate::RecorderInput::Batch(queued_batch) =
            queued.core.back().expect("original queued batch")
        else {
            panic!("original queued batch");
        };
        assert!(Arc::ptr_eq(queued_batch, batch));
    }
    {
        let stats = harness.stats.lock().unwrap();
        assert_eq!(stats.preview.accumulation_ms, 25);
        assert_eq!(
            stats.preview.display_policy.unwrap().reason(),
            DisplayReason::Manual
        );
        assert!(stats.preview.paused);
        assert_eq!(
            stats.visualization.phase,
            wire::VisualizationPhase::Disabled
        );
    }
    let current = current.unwrap();
    assert_eq!(current.requested, original.requested);
    assert_eq!(current.applied, original.applied);
    assert_eq!(current.current_origin, original.current_origin);
    assert_eq!(
        current.visualization.display_mode,
        wire::DisplayMode::Manual
    );
    let frozen_state =
        crate::configuration::decode_configuration_state(&frozen, Some(73), Some(1), None).unwrap();
    assert_eq!(
        frozen_state.visualization.display_mode,
        wire::DisplayMode::Automatic
    );
    assert_eq!(frozen_state.visualization.accumulation_ms, 50);
    queue.push_control(crate::RecorderInput::Stop).unwrap();
    queue.push_control(crate::RecorderInput::Shutdown).unwrap();
    crate::recorder_worker(
        native_stream_types::NativeDeviceInfo {
            name: "synthetic-display-policy".into(),
            serial: "fixture-only".into(),
            width: 8,
            height: 8,
        },
        Arc::clone(&queue),
        Arc::clone(&harness.stats),
        Arc::clone(&harness.bus),
    );
    {
        let stats = harness.stats.lock().unwrap();
        assert_eq!(stats.recording.derived.events_written, 1_005);
        assert_eq!(stats.recording.derived.triggers_written, 6);
        assert!(
            stats.recording.finalized(),
            "{:?}",
            stats.recording.error_text()
        );
        assert_eq!(stats.recording.phase(), wire::RecordingPhase::Completed);
    }
    let bytes = fs::read(&path).unwrap();
    let mut events = Vec::new();
    let mut triggers = Vec::new();
    let mut snapshots = Vec::new();
    for message in mcap::MessageStream::new(&bytes).unwrap() {
        let message = message.unwrap();
        match message.channel.topic.as_str() {
            "/events" => {
                let data = message.data.as_ref();
                let base = u64::from_le_bytes(data[8..16].try_into().unwrap());
                for record in data[16..].as_chunks::<10>().0 {
                    events.push((
                        base + u64::from(u32::from_le_bytes(record[..4].try_into().unwrap())),
                        u16::from_le_bytes(record[4..6].try_into().unwrap()),
                        u16::from_le_bytes(record[6..8].try_into().unwrap()),
                        record[8] != 0,
                    ));
                }
            }
            "/triggers" => {
                let data = message.data.as_ref();
                for record in data[8..].as_chunks::<10>().0 {
                    triggers.push((
                        u64::from_le_bytes(record[..8].try_into().unwrap()),
                        record[8],
                        record[9] != 0,
                    ));
                }
            }
            _ => {}
        }
    }
    let summary = mcap::Summary::read(&bytes).unwrap().unwrap();
    for index in &summary.attachment_indexes {
        let attachment = mcap::read::attachment(&bytes, index).unwrap();
        if attachment.name == "configuration-state.pcapmsg" {
            snapshots.push(attachment.data.into_owned());
        }
    }
    assert_eq!(snapshots.len(), 1);
    let digest: [u8; 32] = sha2::Sha256::digest(&frozen).into();
    let digest: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    let snapshot_digest: [u8; 32] = sha2::Sha256::digest(&snapshots[0]).into();
    let snapshot_digest: String = snapshot_digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(snapshot_digest, digest);
    let expected = [(2_usize, 2_000_u64), (1_001, 4_000), (2, 6_000)]
        .into_iter()
        .flat_map(|(count, start)| {
            (0..count).map(move |index| {
                (
                    start + index as u64 * 1_000 / (count as u64 - 1),
                    (index % 8) as u16,
                    ((index / 8) % 8) as u16,
                    index % 2 == 0,
                )
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(events, expected);
    assert_eq!(
        triggers,
        [2_000_u64, 4_000, 6_000]
            .into_iter()
            .flat_map(|start| [(start, 2, true), (start + 1_000, 2, false)])
            .collect::<Vec<_>>()
    );
}

#[test]
fn native_display_failed_application_keeps_acknowledged_display_and_sensor_shadow() {
    let previous = configuration_state();
    let mut requested = previous.clone();
    requested.request_id += 1;
    requested.visualization.display_mode = wire::DisplayMode::Manual;
    requested.visualization.accumulation_ms = 25;
    let mut current = Some(crate::native_configuration::pending_state(
        requested.clone(),
        &previous,
    ));
    let mut pending = Some(crate::camera_configuration::PendingDisplayConfiguration {
        generation: 1,
        requested,
        previous: previous.clone(),
    });
    let stats = Mutex::new(crate::StreamStats::default());
    stats.lock().unwrap().preview.error = Some("preview settings failure fixture".into());
    let bus = crate::OutputBus::default();
    crate::camera_configuration::reconcile_display_configuration(
        &mut pending,
        &mut current,
        &stats,
        &bus,
    )
    .unwrap();
    let response = current.unwrap();
    assert_eq!(response.apply_status, wire::ApplyStatus::Failed);
    assert_eq!(response.visualization, previous.visualization);
    assert_eq!(
        response.acknowledged_request_id,
        previous.acknowledged_request_id
    );
    assert_eq!(response.current, previous.current);
    assert_eq!(response.applied, previous.applied);
    assert_eq!(response.readback_mode, previous.readback_mode);
    assert!(pending.is_none());
}

#[test]
fn native_display_pause_does_not_strand_an_automatic_acknowledgement() {
    let harness = PreviewHarness::new();
    let previous = configuration_state();
    let mut requested = previous.clone();
    requested.request_id += 1;
    requested.visualization.display_preset = wire::DisplayPreset::Context;
    let mut pending = Some(crate::camera_configuration::PendingDisplayConfiguration {
        generation: 1,
        requested: requested.clone(),
        previous: previous.clone(),
    });
    let mut current = Some(crate::native_configuration::pending_state(
        requested, &previous,
    ));
    let paused = crate::preview::PreviewSettings {
        accumulation_ms: 50,
        target_fps: 120,
        paused: true,
        generation: 2,
        display_mode: wire::DisplayMode::Automatic,
        display_preset: wire::DisplayPreset::Context,
    };
    harness.apply(&paused);
    crate::camera_configuration::reconcile_display_configuration(
        &mut pending,
        &mut current,
        &harness.stats,
        &harness.bus,
    )
    .unwrap();
    assert!(pending.is_none());
    assert_eq!(current.unwrap().acknowledged_request_id, 2);
    assert!(harness.stats.lock().unwrap().preview.paused);
}

#[test]
fn native_display_regressed_host_clock_does_not_replenish_the_update_budget() {
    let now = Instant::now();
    let mut controller =
        AutomaticDisplayController::new(settings(wire::DisplayPreset::Balanced, 50)).unwrap();
    for index in 0..UPDATE_LIMIT {
        controller
            .observe(
                &batch(
                    if index % 2 == 0 { 1_001 } else { 2 },
                    100_000 - index as u64 * 2_000,
                    1_000,
                ),
                now,
            )
            .unwrap();
    }
    assert!(
        controller
            .observe(&batch(1_001, 0, 1_000), now - Duration::from_secs(1))
            .is_none()
    );
    assert_eq!(controller.applied().accumulation_ms, 500);
    assert_eq!(
        controller
            .observe(&batch(1_001, 2_000, 1_000), now + UPDATE_SPAN)
            .unwrap()
            .accumulation_ms,
        5
    );
}

#[test]
fn native_display_monotonic_conversion_rejects_regression_and_overflow() {
    assert_eq!(monotonic_nanoseconds(Duration::from_nanos(42)), Some(42));
    assert_eq!(monotonic_nanoseconds(Duration::from_secs(u64::MAX)), None);
    let now = Instant::now();
    let mut controller = AutomaticDisplayController::new(settings(
        wire::DisplayPreset::Balanced,
        50,
    ))
    .expect("valid balanced display policy");
    assert_eq!(
        controller
            .observe(&batch(1_001, 0, 1_000), now)
            .expect("balanced display observation")
            .accumulation_ms,
        5
    );
    assert!(
        controller
            .observe(&batch(1_001, 2_000, 1_000), now - Duration::from_secs(1))
            .is_none()
    );
    assert_eq!(controller.applied().accumulation_ms, 5);
    assert_eq!(
        controller
            .observe(&batch(2, 2_000, 1_000), now + UPDATE_SPAN)
            .expect("regressed host clock observation")
            .accumulation_ms,
        10
    );
}

#[test]
fn native_display_pure_rate_math_and_typed_policy_errors_are_total() {
    let now = Instant::now();
    let policy = DisplayPolicy::for_preset(wire::DisplayPreset::Balanced).unwrap();
    assert_eq!(
        policy.objective,
        DisplayObjective::TargetEventsPerWindow(5_000)
    );
    assert_eq!(policy.bounds.minimum_ms, 5);
    assert_eq!(policy.bounds.maximum_ms, 500);
    assert_eq!(policy.bounds.step_ms, 5);
    let mut controller =
        AutomaticDisplayController::new(settings(wire::DisplayPreset::Balanced, 50)).unwrap();
    assert!(controller.observe(&batch(2, 0, 0), now).is_none());
    assert_eq!(controller.applied().accumulation_ms, 50);
    let invalid_settings = VisualizationSettings {
        accumulation_ms: 0,
        ..Default::default()
    };
    assert!(matches!(
        AutomaticDisplayController::try_new(invalid_settings),
        Err(DisplayPolicyError::InvalidSettings(_))
    ));
    let mut fixed_rate = settings(wire::DisplayPreset::Balanced, 50);
    fixed_rate.sampling_policy = wire::VisualizationSamplingPolicy::FixedRate;
    assert!(matches!(
        AutomaticDisplayController::try_new(fixed_rate),
        Err(DisplayPolicyError::InvalidSettings(_))
    ));
}
