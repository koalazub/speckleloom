use super::*;
use crate::camera_discovery::{CameraDiscovery, CameraDiscoverySource, CameraDiscoveryState};
use crate::native_usb::UsbEvent;
use crate::process_supervisor::PreviewFrame;
use crate::ui_design;
use ::core::prelude::v1::test;
use gpui::TestAppContext;
use native_camera::{
    CameraCapabilities, CameraDiscoveryError, CameraModelId, CameraProviderId, CameraSerial,
    CameraSupport, CameraUsbSpeed, DiscoveredCamera,
};
use std::sync::{Arc, Mutex};

fn frame(sequence: u64) -> Arc<PreviewFrame> {
    Arc::new(PreviewFrame {
        sequence,
        sensor_clock_us: sequence * 10,
        positive_count: 0,
        negative_count: 0,
        image: Arc::new(gpui::RenderImage::new(vec![image::Frame::new(
            image::RgbaImage::new(4, 3),
        )])),
        sensor_width: 1280,
        sensor_height: 720,
    })
}

fn active_snapshot(source: Source, sequence: u64) -> Snapshot {
    Snapshot {
        phase: Phase::Running,
        source: Some(source),
        camera_ready: source == Source::Camera,
        frame: Some(frame(sequence)),
        ..Snapshot::default()
    }
}

fn fixture_camera(display_name: &str, serial: Option<&str>, supported: bool) -> DiscoveredCamera {
    DiscoveredCamera {
        provider: CameraProviderId::new("fixture"),
        model: CameraModelId::new(format!("fixture-{display_name}")),
        display_name: display_name.into(),
        serial: serial.map_or(CameraSerial::Unavailable, |serial| {
            CameraSerial::Known(serial.into())
        }),
        bus_number: 1,
        address: u8::try_from(display_name.len()).unwrap_or(1),
        speed: CameraUsbSpeed::Super,
        support: if supported {
            CameraSupport::Supported
        } else {
            CameraSupport::Unsupported(
                native_camera::CameraUnsupportedReason::ProviderAdapterMissing,
            )
        },
        capabilities: CameraCapabilities::Unknown,
    }
}

struct FakeDiscovery {
    cameras: Vec<DiscoveredCamera>,
}

impl CameraDiscoverySource for FakeDiscovery {
    fn discover(&self) -> Result<Vec<DiscoveredCamera>, CameraDiscoveryError> {
        Ok(self.cameras.clone())
    }
}

fn fake_discovery(cameras: Vec<DiscoveredCamera>) -> CameraDiscovery {
    CameraDiscovery::new(Arc::new(FakeDiscovery { cameras }))
}

fn no_discovery() -> CameraDiscovery {
    fake_discovery(Vec::new())
}

fn diagnostics_fixture(
    piezo: capture_protocol::PiezoDiagnostics,
    window: Option<capture_protocol::RepresentativeEventWindowDiagnostics>,
) -> capture_protocol::Diagnostics {
    capture_protocol::Diagnostics {
        acquisition: capture_protocol::AcquisitionDiagnostics {
            representative_window: window,
            ..Default::default()
        },
        recording: capture_protocol::RecordingDiagnostics {
            phase: None,
            path: None,
            bytes_written: None,
            events_written: None,
            triggers_written: None,
            queue_bytes: None,
            finalized: false,
            error: None,
            error_category: None,
            outcome: capture_protocol::wire::RecordingOutcome::Unknown,
            raw_evidence: Default::default(),
            derived_mcap: Default::default(),
        },
        preview: capture_protocol::PreviewDiagnostics {
            sequence: Some(1),
            fps: Some(60.0),
            accumulation_ms: Some(50),
            paused: false,
            skipped_batches: Some(0),
            processing_ms: Some(1.0),
            display_adjustment: None,
        },
        visualization: capture_protocol::VisualizationDiagnostics {
            phase: None,
            sampled_events: Some(0),
            skipped_batches: Some(0),
            queue_bytes: Some(0),
            error: None,
        },
        session_generation: 1,
        diagnostic_sequence: 1,
        piezo,
    }
}

struct SequencedDiscovery {
    results: Mutex<std::collections::VecDeque<Vec<DiscoveredCamera>>>,
}

impl CameraDiscoverySource for SequencedDiscovery {
    fn discover(&self) -> Result<Vec<DiscoveredCamera>, CameraDiscoveryError> {
        Ok(self
            .results
            .lock()
            .expect("lock preferences")
            .pop_front()
            .unwrap_or_default())
    }
}

fn sequenced_discovery(results: Vec<Vec<DiscoveredCamera>>) -> CameraDiscovery {
    CameraDiscovery::new(Arc::new(SequencedDiscovery {
        results: Mutex::new(results.into()),
    }))
}

struct CountingDiscovery {
    cameras: Vec<DiscoveredCamera>,
    count: Arc<std::sync::atomic::AtomicUsize>,
}

impl CameraDiscoverySource for CountingDiscovery {
    fn discover(&self) -> Result<Vec<DiscoveredCamera>, CameraDiscoveryError> {
        self.count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(self.cameras.clone())
    }
}

fn temp_settings_path() -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQUENCE: AtomicU64 = AtomicU64::new(1);
    std::env::temp_dir().join(format!(
        "prophesee-shell-settings-{}-{}.conf",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ))
}

fn press_and_release_keys(window_cx: &mut gpui::VisualTestContext, keys: &'static str) {
    for key in keys.split_whitespace() {
        let keystroke = gpui::Keystroke::parse(key).expect("shell layout test operation");
        window_cx.simulate_event(gpui::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        window_cx.simulate_event(gpui::KeyUpEvent { keystroke });
        window_cx.update(|window, app| window.draw(app).clear(app));
    }
}

fn layout_snapshot(
    window_cx: &mut gpui::VisualTestContext,
    selectors: &[&'static str],
) -> Vec<(&'static str, gpui::Bounds<gpui::Pixels>)> {
    selectors
        .iter()
        .map(|selector| {
            (
                *selector,
                window_cx
                    .debug_bounds(selector)
                    .expect("missing layout region"),
            )
        })
        .collect()
}

fn assert_layout_unchanged(
    before: &[(&'static str, gpui::Bounds<gpui::Pixels>)],
    after: &[(&'static str, gpui::Bounds<gpui::Pixels>)],
) {
    assert_eq!(before.len(), after.len());
    for ((name, before), (_, after)) in before.iter().zip(after.iter()) {
        let same = |left: gpui::Pixels, right: gpui::Pixels| {
            (f32::from(left) - f32::from(right)).abs() <= 0.5
        };
        assert!(
            same(before.origin.x, after.origin.x)
                && same(before.origin.y, after.origin.y)
                && same(before.size.width, after.size.width)
                && same(before.size.height, after.size.height),
            "layout region {name} moved from {before:?} to {after:?}"
        );
    }
}

fn mount(
    cx: &mut TestAppContext,
    source: Source,
    supervisor: Supervisor,
    discovery: CameraDiscovery,
) -> (gpui::Entity<CaptureWindow>, &mut gpui::VisualTestContext) {
    let preferences = Arc::new(Mutex::new(settings::Settings::default()));
    cx.add_window_view(move |window, view_cx| {
        let focus_handle = view_cx.focus_handle();
        focus_handle.focus(window, view_cx);
        let subscription = supervisor.subscribe();
        let task = view_cx.spawn(async move |_, _| {});
        CaptureWindow {
            status: "Shell fixture".into(),
            focus_handle,
            preferences,
            preferences_path: temp_settings_path(),
            settings_load_warning: None,
            settings_recovery_path: None,
            settings_handle: crate::gpui_task::WindowSlot::default(),
            settings_subscription: None,
            camera_controls_handle: crate::gpui_task::WindowSlot::default(),
            recording_context_handle: crate::gpui_task::WindowSlot::default(),
            provenance: super::ProvenanceWindowState::default(),
            supervisor,
            _snapshot_subscription: subscription,
            _snapshot_task: task,
            close_state: std::rc::Rc::new(std::cell::RefCell::new(CloseWaitState::default())),
            source_mode: CaptureSourceMode::selection(source),
            replay_analysis: view_cx.new(crate::replay_analysis_ui::ReplayAnalysisPanel::new),
            telemetry: view_cx.new(|cx| crate::telemetry_ui::TelemetryPanel::new(window, cx)),
            capture_view_model: crate::CaptureViewCache::default(),
            replay_selection_generation: 0,
            command_state: crate::command_state::CommandState::default(),
            show_event_view: true,
            preview_focus_mode: false,
            centre_view: super::CentreView::Events,
            centre_panes: Default::default(),
            show_telemetry_details: false,
            show_session_details: false,
            show_error_details: false,
            dismissed_notifications: NotificationDismissals::default(),
            pending_bench_apply: None,
            shaker_amplifier_power: crate::ShakerAmplifierPower::Off,
            error_details_focus_handle: view_cx.focus_handle(),
            error_retry_focus_handle: view_cx.focus_handle(),
            connection_focus_handle: view_cx.focus_handle(),
            camera_discovery: discovery,
            camera_discovery_task: None,
            camera_usb_event_pending: false,
            camera_usb_reconcile_pending: false,
            camera_usb_reconcile_generation: 0,
            calibrated_recording_deadline: None,
            calibrated_recording_deadline_generation: None,
            recording_preparation_deadline: None,
            auto_calibration: AutoCalibrationLifecycle::default(),
            idle_sleep_guard: None,
            idle_sleep_task: None,
            layout_observations: None,
            layout_state: LayoutState::default(),
            pending_recording_path: None,
            inline_name_edit: Default::default(),
            recording_clock: Default::default(),
            full_screen: false,
            output_path: PathBuf::new(),
            replay_selection: crate::replay_selection::ReplaySelection::Empty,
            pending_launch: None,
            paint_evidence: Default::default(),
            preview_textures: Default::default(),
            preview_errors: Default::default(),
            preview_view: Default::default(),
            preview_focus_handle: view_cx.focus_handle(),
            piezo_focus_handle: view_cx.focus_handle(),
            piezo_view: std::rc::Rc::new(std::cell::RefCell::new(PiezoViewState::default())),
            command_palette: None,
            command_palette_focus: view_cx.focus_handle(),
            pending_settings_highlight: None,
            agent_bridge: None,
            bridge_command_queue: agent_bridge::BridgeCommandQueue::new(),
            voice_listener: VoiceListenerLifecycle::Stopped { next_generation: 1 },
            voice_listener_status: std::sync::Arc::new(std::sync::Mutex::new(
                crate::voice_commands::VoiceListenerStatus::Stopped,
            )),
            voice_window_gate: crate::voice_commands::new_voice_window_gate(false),
            _subscriptions: Vec::new(),
        }
    })
}

fn displayed_recording_name(view: &CaptureWindow) -> String {
    let snapshot = view.supervisor.snapshot();
    let active = matches!(
        snapshot.phase,
        Phase::Starting | Phase::Running | Phase::Stopping
    );
    let recording_file = view
        .command_state
        .recording_path()
        .and_then(|path| Path::new(path).file_name())
        .map(|name| name.to_string_lossy().into_owned());
    crate::recording_presentation::RecordingPresentation::from_state(
        view.command_state.recording_phase(),
        active,
        recording_file.as_deref(),
        view.pending_recording_path.as_deref(),
        "Trials",
    )
    .name
}

#[gpui::test]
async fn recording_replaces_the_camera_chips_and_stacks_its_status_above_actions(
    cx: &mut TestAppContext,
) {
    let supervisor = Supervisor::new();
    let diagnostics = capture_protocol::Diagnostics {
        acquisition: capture_protocol::AcquisitionDiagnostics {
            sensor_clock_us: Some(2_000_000),
            total_events: Some(1_000_000),
            positive_events: Some(500_000),
            negative_events: Some(500_000),
            total_rate_hz: Some(10_000.0),
            positive_rate_hz: Some(5_000.0),
            negative_rate_hz: Some(5_000.0),
            backlog: Some(0),
            dropped_packets: Some(0),
            dropped_packets_available: true,
            delivery_latency_ms: Some(1.0),
            driver_status_available: true,
            representative_window: None,
        },
        recording: capture_protocol::RecordingDiagnostics {
            phase: Some(capture_protocol::wire::RecordingPhase::Recording),
            path: Some("/captures/trial.mcap".into()),
            bytes_written: Some(1_250_000),
            events_written: Some(1_000_000),
            triggers_written: Some(4),
            queue_bytes: Some(0),
            finalized: false,
            error: None,
            error_category: None,
            outcome: capture_protocol::wire::RecordingOutcome::Unknown,
            raw_evidence: Default::default(),
            derived_mcap: Default::default(),
        },
        preview: capture_protocol::PreviewDiagnostics {
            sequence: Some(1),
            fps: Some(60.0),
            accumulation_ms: Some(50),
            paused: false,
            skipped_batches: Some(0),
            processing_ms: Some(1.0),
            display_adjustment: None,
        },
        visualization: capture_protocol::VisualizationDiagnostics {
            phase: None,
            sampled_events: Some(0),
            skipped_batches: Some(0),
            queue_bytes: Some(0),
            error: None,
        },
        session_generation: 1,
        diagnostic_sequence: 1,
        piezo: Default::default(),
    };
    let snapshot = Snapshot {
        phase: Phase::Running,
        source: Some(Source::Camera),
        camera_ready: true,
        diagnostics: Some(diagnostics),
        frame: Some(frame(1)),
        ..Snapshot::default()
    };
    let _control = supervisor.install_test_control_channel(snapshot);
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor.clone(), no_discovery());
    capture.update(window_cx, |view, cx| {
        let snapshot = view.supervisor.snapshot();
        view.command_state.reconcile(&snapshot);
        view.recording_clock.observe(
            view.command_state.recording_phase(),
            snapshot
                .diagnostics
                .as_ref()
                .and_then(|diagnostics| diagnostics.acquisition.sensor_clock_us),
            std::time::Instant::now(),
        );
        cx.notify();
    });
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1_000.), px(900.)));
    assert_eq!(
        capture.read_with(window_cx, |view, _| view.command_state.recording_phase()),
        Some(capture_protocol::wire::RecordingPhase::Recording)
    );
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    assert!(window_cx.debug_bounds("recording-state").is_some());
    assert!(window_cx.debug_bounds("recording-elapsed").is_some());
    assert!(window_cx.debug_bounds("camera-hardware").is_none());
    assert!(window_cx.debug_bounds("camera-connection").is_none());
    assert!(window_cx.debug_bounds("recording-status").is_none());
    window_cx
        .debug_bounds("calibrate-toggle")
        .expect("calibrate action");
}

#[gpui::test]
async fn pending_recording_rename_updates_displayed_name_before_recording(cx: &mut TestAppContext) {
    let supervisor = Supervisor::new();
    let diagnostics = capture_protocol::Diagnostics {
        acquisition: capture_protocol::AcquisitionDiagnostics {
            sensor_clock_us: Some(2_000_000),
            total_events: Some(1_000_000),
            positive_events: Some(500_000),
            negative_events: Some(500_000),
            total_rate_hz: Some(10_000.0),
            positive_rate_hz: Some(5_000.0),
            negative_rate_hz: Some(5_000.0),
            backlog: Some(0),
            dropped_packets: Some(0),
            dropped_packets_available: true,
            delivery_latency_ms: Some(1.0),
            driver_status_available: true,
            representative_window: None,
        },
        recording: capture_protocol::RecordingDiagnostics {
            phase: Some(capture_protocol::wire::RecordingPhase::Completed),
            path: Some("/captures/previous.mcap".into()),
            bytes_written: Some(1_536),
            events_written: Some(1_000),
            triggers_written: Some(0),
            queue_bytes: Some(0),
            finalized: true,
            error: None,
            error_category: None,
            outcome: capture_protocol::wire::RecordingOutcome::Completed,
            raw_evidence: Default::default(),
            derived_mcap: Default::default(),
        },
        preview: capture_protocol::PreviewDiagnostics {
            sequence: Some(1),
            fps: Some(60.0),
            accumulation_ms: Some(50),
            paused: false,
            skipped_batches: Some(0),
            processing_ms: Some(1.0),
            display_adjustment: None,
        },
        visualization: capture_protocol::VisualizationDiagnostics {
            phase: None,
            sampled_events: Some(0),
            skipped_batches: Some(0),
            queue_bytes: Some(0),
            error: None,
        },
        session_generation: 1,
        diagnostic_sequence: 1,
        piezo: Default::default(),
    };
    let snapshot = Snapshot {
        phase: Phase::Running,
        source: Some(Source::Camera),
        camera_ready: true,
        diagnostics: Some(diagnostics),
        frame: Some(frame(1)),
        output_bytes: 1_536,
        ..Snapshot::default()
    };
    let _control = supervisor.install_test_control_channel(snapshot);
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor.clone(), no_discovery());
    let directory = tempfile::tempdir().expect("temporary directory");
    let output_dir = directory.path().to_path_buf();
    capture.update(window_cx, |view, cx| {
        let mut preferences = view
            .preferences
            .lock()
            .expect("lock preferences");
        let changed = preferences
            .changed(crate::settings::SettingsChanges {
                output_dir: Some(output_dir.clone()),
                ..Default::default()
            })
            .expect("changed settings");
        *preferences = changed;
        let snapshot = view.supervisor.snapshot();
        view.command_state.reconcile(&snapshot);
        cx.notify();
    });
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1_000.), px(900.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    assert_eq!(
        capture.read_with(window_cx, |view, _| view.command_state.recording_phase()),
        Some(capture_protocol::wire::RecordingPhase::Completed)
    );
    assert_eq!(
        capture.read_with(window_cx, |view, _| displayed_recording_name(view)),
        "previous.mcap"
    );

    window_cx.update(|window, app| {
        capture.update(app, |view, cx| {
            view.begin_pending_recording_name(window, cx)
        });
    });
    assert!(capture.read_with(window_cx, |view, _| {
        view.inline_name_edit
            .is_editing(super::inline_name_edit::InlineNameTarget::NextRecording)
    }));
    capture.update(window_cx, |view, cx| view.cancel_inline_name(cx));
    assert_eq!(
        capture.read_with(window_cx, |view, _| displayed_recording_name(view)),
        "previous.mcap"
    );
    assert!(capture.read_with(window_cx, |view, _| view.pending_recording_path.is_none()));

    window_cx.update(|window, app| {
        capture.update(app, |view, cx| {
            view.begin_pending_recording_name(window, cx)
        });
    });
    capture.update(window_cx, |view, cx| {
        view.commit_inline_name("renamed-next".into(), cx)
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    assert_eq!(
        capture.read_with(window_cx, |view, _| view.command_state.recording_phase()),
        Some(capture_protocol::wire::RecordingPhase::Completed)
    );
    assert_eq!(
        capture.read_with(window_cx, |view, _| view.pending_recording_path.clone()),
        Some(output_dir.join("renamed-next.mcap"))
    );
    assert_eq!(
        capture.read_with(window_cx, |view, _| displayed_recording_name(view)),
        "renamed-next.mcap"
    );

    window_cx.update(|window, app| {
        capture.update(app, |view, cx| {
            view.begin_pending_recording_name(window, cx)
        });
    });
    capture.update(window_cx, |view, cx| view.cancel_inline_name(cx));
    assert_eq!(
        capture.read_with(window_cx, |view, _| displayed_recording_name(view)),
        "renamed-next.mcap"
    );
}

#[gpui::test]
async fn shell_stays_inside_the_minimum_window_size(cx: &mut TestAppContext) {
    let (_capture, window_cx) = mount(cx, Source::Camera, Supervisor::new(), no_discovery());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(
        handle,
        gpui::size(px(ui_design::MIN_WIDTH), px(ui_design::MIN_HEIGHT)),
    );
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));
    for selector in [
        "capture-toolbar",
        "preview-card",
        "shell-center",
        "shell-left-rail",
        "shell-right-rail",
        "centre-view-events",
        "centre-view-split",
        "centre-view-piezo",
        "event-details",
    ] {
        let bounds = window_cx
            .debug_bounds(selector)
            .expect("rendered shell region at minimum size");
        let right = f32::from(bounds.origin.x) + f32::from(bounds.size.width);
        assert!(
            f32::from(bounds.origin.x) >= 0.0 && right <= ui_design::MIN_WIDTH,
            "shell region {selector} escapes the minimum window width: {bounds:?}"
        );
    }
}

#[gpui::test]
async fn split_view_stacks_event_and_piezo_panes_without_overlap(cx: &mut TestAppContext) {
    let (_capture, window_cx) = mount(cx, Source::Camera, Supervisor::new(), no_discovery());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1200.), px(800.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    let split = window_cx
        .debug_bounds("centre-view-split")
        .expect("split view toggle");
    window_cx.simulate_click(split.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));

    let outer = window_cx
        .debug_bounds("preview-panes")
        .expect("preview panes outer");
    let event_pane = window_cx.debug_bounds("event-image").expect("event pane");
    let piezo_pane = window_cx
        .debug_bounds("piezo-contact-view")
        .expect("piezo pane in split view");
    let event_bottom = f32::from(event_pane.origin.y) + f32::from(event_pane.size.height);
    let piezo_top = f32::from(piezo_pane.origin.y);
    assert!(
        piezo_top >= event_bottom - 1.0 && piezo_top <= event_bottom + 10.0,
        "piezo pane must start after the event pane ends (pane gap only): event bottom {event_bottom}, piezo top {piezo_top}"
    );
    let outer_height = f32::from(outer.size.height);
    let piezo_height = f32::from(piezo_pane.size.height);
    assert!(
        piezo_height > 0.0 && piezo_height < outer_height,
        "split piezo pane height {piezo_height} must be within outer height {outer_height}"
    );

    let contact = window_cx
        .debug_bounds("centre-view-piezo")
        .expect("contact view toggle");
    window_cx.simulate_click(contact.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(
        window_cx.debug_bounds("event-image").is_none(),
        "event pane unmounts in full contact view so it cannot be clipped by the graph"
    );
    let piezo_full = window_cx
        .debug_bounds("piezo-contact-view")
        .expect("piezo pane in contact view");
    let outer_full = window_cx
        .debug_bounds("preview-panes")
        .expect("preview panes outer");
    assert!(
        f32::from(piezo_full.size.height) >= f32::from(outer_full.size.height) - 6.0,
        "contact view piezo pane fills the preview area"
    );
}

#[gpui::test]
async fn right_rail_sections_follow_centre_view(cx: &mut TestAppContext) {
    let (capture, window_cx) = mount(cx, Source::Camera, Supervisor::new(), no_discovery());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1200.), px(800.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    assert_eq!(
        capture.read_with(window_cx, |view, _| view.centre_view),
        super::CentreView::Events
    );
    assert!(
        window_cx.debug_bounds("event-details").is_some(),
        "event details visible in Events centre view"
    );
    assert!(
        window_cx.debug_bounds("piezo-metrics").is_none(),
        "contact section hidden in Events centre view"
    );

    let split = window_cx
        .debug_bounds("centre-view-split")
        .expect("split view toggle");
    window_cx.simulate_click(split.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(
        capture.read_with(window_cx, |view, _| view.centre_view),
        super::CentreView::Split
    );
    let event_details = window_cx
        .debug_bounds("event-details")
        .expect("event details visible in Split centre view");
    let piezo_metrics = window_cx
        .debug_bounds("piezo-metrics")
        .expect("contact section visible in Split centre view");
    assert!(
        f32::from(event_details.origin.y) < f32::from(piezo_metrics.origin.y),
        "event details stack above contact in Split centre view"
    );

    let contact = window_cx
        .debug_bounds("centre-view-piezo")
        .expect("contact view toggle");
    window_cx.simulate_click(contact.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(
        capture.read_with(window_cx, |view, _| view.centre_view),
        super::CentreView::Piezo
    );
    assert!(
        window_cx.debug_bounds("event-details").is_none(),
        "event details hidden in Contact centre view"
    );
    assert!(
        window_cx.debug_bounds("piezo-metrics").is_some(),
        "contact section visible in Contact centre view"
    );

    let events = window_cx
        .debug_bounds("centre-view-events")
        .expect("events view toggle");
    window_cx.simulate_click(events.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(
        capture.read_with(window_cx, |view, _| view.centre_view),
        super::CentreView::Events
    );
    assert!(
        window_cx.debug_bounds("event-details").is_some(),
        "event details visible again after switching back to Events at runtime"
    );
    assert!(
        window_cx.debug_bounds("piezo-metrics").is_none(),
        "contact section hidden again after switching back to Events at runtime"
    );
}

#[gpui::test]
async fn rail_collapse_controls_live_in_the_splitters(cx: &mut TestAppContext) {
    let (capture, window_cx) = mount(cx, Source::Camera, Supervisor::new(), no_discovery());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1_200.), px(800.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    assert!(window_cx.debug_bounds("left-rail-collapse").is_some());
    assert!(window_cx.debug_bounds("right-rail-collapse").is_some());
    assert!(window_cx.debug_bounds("left-rail-toggle").is_none());
    assert!(window_cx.debug_bounds("right-rail-toggle").is_none());

    let left = window_cx.debug_bounds("left-rail-collapse").expect("shell layout test operation");
    window_cx.simulate_click(left.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    assert!(capture.read_with(window_cx, |view, _| {
        view.layout_state.is_collapsed(RailSide::Left)
    }));
    assert!(window_cx.debug_bounds("left-rail-collapsed").is_some());
    assert!(window_cx.debug_bounds("left-rail-expand").is_some());
    assert!(window_cx.debug_bounds("left-rail-collapse").is_none());

    let expand = window_cx.debug_bounds("left-rail-expand").expect("shell layout test operation");
    window_cx.simulate_click(expand.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    assert!(window_cx.debug_bounds("left-rail-collapse").is_some());
    assert!(window_cx.debug_bounds("left-rail-collapsed").is_none());

    let right = window_cx.debug_bounds("right-rail-collapse").expect("shell layout test operation");
    window_cx.simulate_click(right.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    assert!(window_cx.debug_bounds("right-rail-collapsed").is_some());
    assert!(window_cx.debug_bounds("right-rail-expand").is_some());
}

#[gpui::test]
async fn mounted_camera_error_exposes_keyboard_details_and_retry(cx: &mut TestAppContext) {
    let supervisor = Supervisor::new();
    let detail = format!(
        "could not open a supported event camera. Fixture detail {}",
        "USB lookup".repeat(80)
    );
    let diagnostic = super::session_diagnostics::SessionDiagnostic::from_category(
        super::session_diagnostics::DiagnosticCategory::CameraUnavailable,
        &detail,
    );
    let _control = supervisor.install_test_control_channel(Snapshot {
        phase: Phase::Error,
        source: Some(Source::Camera),
        message: "No camera connected".into(),
        session_errors: vec![diagnostic],
        ..Snapshot::default()
    });
    let snapshot = supervisor.snapshot();
    let session_error = snapshot
        .session_errors
        .first()
        .expect("session error fixture");
    assert!(session_error.title().contains("No camera connected"));
    assert_eq!(
        session_error.category,
        super::session_diagnostics::DiagnosticCategory::CameraUnavailable
    );
    assert_eq!(session_error.category.as_str(), "camera_unavailable");
    assert!(
        session_error.detail.len()
            <= crate::session_diagnostics::MAX_DIAGNOSTIC_DETAIL_BYTES
    );

    let (capture, window_cx) = mount(cx, Source::Camera, supervisor.clone(), no_discovery());
    let (details_focus, retry_focus) = capture.read_with(window_cx, |view, _| {
        (
            view.error_details_focus_handle.clone(),
            view.error_retry_focus_handle.clone(),
        )
    });
    window_cx.update(|window, app| details_focus.focus(window, app));
    press_and_release_keys(window_cx, "enter");
    assert!(capture.read_with(window_cx, |view, _| view.show_error_details));
    press_and_release_keys(window_cx, "shift-tab");
    let (retry_focused, focused) = window_cx.update(|window, app| {
        (
            retry_focus.contains_focused(window, app),
            window.focused(app),
        )
    });
    assert!(
        retry_focused,
        "Retry Camera is not reachable by keyboard: focused={focused:?}, retry={retry_focus:?}, details={details_focus:?}"
    );
    assert!(
        supervisor
            .snapshot()
            .session_errors
            .first()
            .expect("session error fixture")
            .can_retry_camera()
    );
    assert_eq!(supervisor.snapshot().source, Some(Source::Camera));
    assert!(window_cx.debug_bounds("urgent-banner").is_none());
    assert!(window_cx.debug_bounds("notification-tray").is_some());
    assert!(window_cx.debug_bounds("session-error-panel").is_some());
    assert!(
        window_cx
            .debug_bounds("diagnostics-session-error-dismiss")
            .is_some()
    );
}

#[gpui::test]
async fn mounted_camera_rail_shows_detected_hardware_without_interrupting_a_session(
    cx: &mut TestAppContext,
) {
    let supervisor = Supervisor::new();
    let discovery = fake_discovery(vec![fixture_camera("Workshop Camera", Some("SN-42"), true)]);
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor.clone(), discovery);
    let _control = supervisor.install_test_control_channel(active_snapshot(Source::Synthetic, 3));
    capture.update(window_cx, |view, cx| {
        view.request_camera_discovery(CameraDiscoveryOrigin::UsbEvent, cx)
    });
    window_cx.run_until_parked();

    let (state, status, prompt) = capture.read_with(window_cx, |view, _| {
        (
            view.camera_discovery.state().clone(),
            view.status.clone(),
            view.camera_discovery.auto_connect_prompt().cloned(),
        )
    });
    assert_eq!(state.supported_count(), 1);
    let cameras = state.detected_cameras();
    assert_eq!(cameras.len(), 1);
    let camera = cameras.first().expect("detected camera fixture");
    assert_eq!(camera.display_name, "Workshop Camera");
    assert_eq!(camera.serial, CameraSerial::Known("SN-42".into()));
    let prompt = prompt.expect("detected camera exposes an auto-connect prompt");
    assert_eq!(prompt.camera.display_name, "Workshop Camera");
    assert_eq!(prompt.camera.serial, CameraSerial::Known("SN-42".into()));
    assert!(status.starts_with(prompt.label()));
    assert_eq!(
        ui_design::CameraConnectionState::from_snapshot(&supervisor.snapshot()),
        ui_design::CameraConnectionState::Disconnected
    );
    assert_eq!(supervisor.snapshot().phase, Phase::Running);
    assert_eq!(supervisor.snapshot().source, Some(Source::Synthetic));
}

#[gpui::test]
async fn mounted_connect_camera_reports_multiple_cameras_without_starting_a_session(
    cx: &mut TestAppContext,
) {
    let supervisor = Supervisor::new();
    let discovery = fake_discovery(vec![
        fixture_camera("First Camera", Some("SN-1"), true),
        fixture_camera("Second Camera", Some("SN-2"), true),
    ]);
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor.clone(), discovery);
    capture.update(window_cx, |view, cx| view.connect_camera(cx));
    window_cx.run_until_parked();

    let (state, status) = capture.read_with(window_cx, |view, _| {
        (view.camera_discovery.state().clone(), view.status.clone())
    });
    assert_eq!(state.supported_count(), 2);
    assert_eq!(
        state.hardware_state(),
        ui_design::CameraHardwareState::Detected
    );
    assert_eq!(
        status,
        crate::camera_discovery::ManualConnectDecision::Multiple { supported_count: 2 }
            .status_message()
            .expect("multiple-camera decision reports guidance")
    );
    assert_eq!(supervisor.snapshot().phase, Phase::Idle);
}

#[gpui::test]
async fn mounted_usb_events_refresh_detection_and_clear_the_prompt_on_detach(
    cx: &mut TestAppContext,
) {
    let supervisor = Supervisor::new();
    let discovery = sequenced_discovery(vec![
        vec![fixture_camera("Workshop Camera", Some("SN-42"), true)],
        Vec::new(),
    ]);
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor.clone(), discovery);
    let _control = supervisor.install_test_control_channel(active_snapshot(Source::Synthetic, 4));

    capture.update(window_cx, |view, cx| {
        view.handle_usb_event(UsbEvent::Attached, cx)
    });
    window_cx
        .cx
        .executor()
        .advance_clock(crate::shell::USB_TOPOLOGY_COALESCE_DELAY);
    window_cx.run_until_parked();
    let detected = capture.read_with(window_cx, |view, _| {
        (
            view.camera_discovery.state().clone(),
            view.camera_discovery.auto_connect_prompt().cloned(),
        )
    });
    assert!(matches!(
        detected.0,
        CameraDiscoveryState::Detected(ref cameras) if cameras.len() == 1
    ));
    assert!(detected.1.is_some());

    capture.update(window_cx, |view, cx| {
        view.handle_usb_event(UsbEvent::Detached, cx)
    });
    window_cx
        .cx
        .executor()
        .advance_clock(crate::shell::USB_TOPOLOGY_COALESCE_DELAY);
    window_cx.run_until_parked();
    let detached = capture.read_with(window_cx, |view, _| {
        (
            view.camera_discovery.state().clone(),
            view.camera_discovery.auto_connect_prompt().cloned(),
        )
    });
    assert_eq!(detached.0, CameraDiscoveryState::NotFound);
    assert!(detached.1.is_none());
    assert_eq!(supervisor.snapshot().phase, Phase::Running);
}

#[gpui::test]
async fn mounted_usb_event_burst_coalesces_into_one_discovery_probe(cx: &mut TestAppContext) {
    let supervisor = Supervisor::new();
    let probes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let discovery = CameraDiscovery::new(Arc::new(CountingDiscovery {
        cameras: vec![fixture_camera("Workshop Camera", Some("SN-42"), true)],
        count: Arc::clone(&probes),
    }));
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor.clone(), discovery);
    let _control = supervisor.install_test_control_channel(active_snapshot(Source::Synthetic, 5));
    for event in [
        UsbEvent::Attached,
        UsbEvent::Detached,
        UsbEvent::Attached,
        UsbEvent::Detached,
    ] {
        capture.update(window_cx, |view, cx| view.handle_usb_event(event, cx));
        window_cx
            .cx
            .executor()
            .advance_clock(Duration::from_millis(20));
        window_cx.run_until_parked();
        assert_eq!(
            probes.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "events arriving inside the coalescing interval must extend the deadline"
        );
    }
    window_cx
        .cx
        .executor()
        .advance_clock(Duration::from_millis(5));
    window_cx.run_until_parked();
    assert_eq!(
        probes.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "a USB topology burst must coalesce into one serialized probe"
    );
}

#[gpui::test]
async fn mounted_left_rail_drag_continues_outside_the_handle(cx: &mut TestAppContext) {
    let (capture, window_cx) = mount(cx, Source::Camera, Supervisor::new(), no_discovery());
    let handle_window = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle_window, gpui::size(px(1800.), px(900.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    let handle = window_cx
        .debug_bounds("left-rail-resize")
        .expect("left resize handle");
    window_cx.simulate_mouse_move(handle.center(), None, gpui::Modifiers::default());
    window_cx.simulate_mouse_down(
        handle.center(),
        gpui::MouseButton::Left,
        gpui::Modifiers::default(),
    );
    window_cx.simulate_mouse_move(
        gpui::point(px(1500.), handle.center().y),
        Some(gpui::MouseButton::Left),
        gpui::Modifiers::default(),
    );
    window_cx.simulate_mouse_move(
        gpui::point(px(1700.), handle.center().y),
        Some(gpui::MouseButton::Left),
        gpui::Modifiers::default(),
    );
    window_cx.simulate_mouse_up(
        gpui::point(px(1700.), handle.center().y),
        gpui::MouseButton::Left,
        gpui::Modifiers::default(),
    );
    window_cx.update(|window, app| window.draw(app).clear(app));

    let (left_width, right_width) = capture.read_with(window_cx, |view, _| {
        (
            view.layout_state.width(RailSide::Left),
            view.layout_state.width(RailSide::Right),
        )
    });
    assert!(
        left_width >= 0.9 * 1800.0,
        "left rail stopped at {left_width} in an 1800px window"
    );
    assert_eq!(right_width, ui_design::RAIL_DEFAULT_WIDTH);
    let moved_handle = window_cx
        .debug_bounds("left-rail-resize")
        .expect("left resize handle after drag");
    assert!(
        f32::from(moved_handle.origin.x) >= 1600.0,
        "left handle rendered at {} after drag",
        f32::from(moved_handle.origin.x)
    );
    assert!(!capture.read_with(window_cx, |view, _| view.layout_state.drag.is_some()));
}

#[gpui::test]
async fn mounted_right_rail_drag_continues_outside_the_handle(cx: &mut TestAppContext) {
    let (capture, window_cx) = mount(cx, Source::Camera, Supervisor::new(), no_discovery());
    let handle_window = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle_window, gpui::size(px(1800.), px(900.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    let handle = window_cx
        .debug_bounds("right-rail-resize")
        .expect("right resize handle");
    window_cx.simulate_mouse_move(handle.center(), None, gpui::Modifiers::default());
    window_cx.simulate_mouse_down(
        handle.center(),
        gpui::MouseButton::Left,
        gpui::Modifiers::default(),
    );
    window_cx.simulate_mouse_move(
        gpui::point(px(300.), handle.center().y),
        Some(gpui::MouseButton::Left),
        gpui::Modifiers::default(),
    );
    window_cx.simulate_mouse_move(
        gpui::point(px(120.), handle.center().y),
        Some(gpui::MouseButton::Left),
        gpui::Modifiers::default(),
    );
    window_cx.simulate_mouse_up(
        gpui::point(px(120.), handle.center().y),
        gpui::MouseButton::Left,
        gpui::Modifiers::default(),
    );
    window_cx.update(|window, app| window.draw(app).clear(app));

    let (left_width, right_width) = capture.read_with(window_cx, |view, _| {
        (
            view.layout_state.width(RailSide::Left),
            view.layout_state.width(RailSide::Right),
        )
    });
    assert!(
        right_width >= 0.9 * 1800.0,
        "right rail stopped at {right_width} in an 1800px window"
    );
    assert_eq!(left_width, ui_design::RAIL_DEFAULT_WIDTH);
    let moved_handle = window_cx
        .debug_bounds("right-rail-resize")
        .expect("right resize handle after drag");
    assert!(
        f32::from(moved_handle.origin.x) < f32::from(handle.origin.x) - 1000.0,
        "right handle rendered at {} after drag from {}",
        f32::from(moved_handle.origin.x),
        f32::from(handle.origin.x)
    );
    assert!(!capture.read_with(window_cx, |view, _| view.layout_state.drag.is_some()));
}

#[gpui::test]
fn telemetry_rail_section_follows_developer_mode(cx: &mut TestAppContext) {
    let (view, window_cx) = mount(cx, Source::Replay, Supervisor::new(), no_discovery());
    window_cx.simulate_resize(gpui::size(px(1200.), px(900.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(window_cx.debug_bounds("telemetry-section").is_none());
    assert!(
        window_cx.debug_bounds("session-details-toggle").is_some(),
        "diagnostics details stay available without developer mode"
    );
    view.update(window_cx, |view, cx| {
        let mut preferences = view
            .preferences
            .lock()
            .expect("lock preferences");
        let changed = preferences
            .changed(crate::settings::SettingsChanges {
                developer_mode: Some(true),
                ..Default::default()
            })
            .expect("changed settings");
        *preferences = changed;
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(window_cx.debug_bounds("telemetry-section").is_some());
}

#[gpui::test]
async fn recording_pane_tops_right_rail_and_bench_toggle_flips_preferences(
    cx: &mut TestAppContext,
) {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor.clone(), no_discovery());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1200.), px(1800.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    let recording_pane = window_cx
        .debug_bounds("recording-pane")
        .expect("recording pane");
    let rerun_pane = window_cx
        .debug_bounds("shell-rerun-pane")
        .expect("rerun pane");
    assert!(
        f32::from(recording_pane.origin.y) < f32::from(rerun_pane.origin.y),
        "recording pane {recording_pane:?} must top rerun pane {rerun_pane:?}"
    );
    assert!(
        (f32::from(recording_pane.origin.x) - f32::from(rerun_pane.origin.x)).abs() < 1.0,
        "recording pane must share the right rail x with the rerun pane"
    );

    let record_toggle = window_cx
        .debug_bounds("record-toggle")
        .expect("record toggle");
    let bench_toggle = window_cx
        .debug_bounds("recording-bench-toggle")
        .expect("bench toggle");
    let choose_folder = window_cx
        .debug_bounds("choose-folder")
        .expect("choose folder");
    assert!(
        f32::from(bench_toggle.origin.y) > f32::from(record_toggle.origin.y),
        "bench toggle {bench_toggle:?} must sit below record toggle {record_toggle:?}"
    );
    assert!(
        f32::from(bench_toggle.origin.y) < f32::from(choose_folder.origin.y),
        "bench toggle {bench_toggle:?} must sit above folder controls {choose_folder:?}"
    );
    assert!(!capture.read_with(window_cx, |view, _| {
        view.preferences
            .lock()
            .expect("lock preferences")
            .darken_bench_displays()
    }));
    assert!(!supervisor.bench_displays_required());

    window_cx.simulate_click(bench_toggle.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(capture.read_with(window_cx, |view, _| {
        view.preferences
            .lock()
            .expect("lock preferences")
            .darken_bench_displays()
    }));
    assert!(supervisor.bench_displays_required());

    let bench_toggle_after = window_cx
        .debug_bounds("recording-bench-toggle")
        .expect("bench toggle after enabling");
    window_cx.simulate_click(bench_toggle_after.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(!capture.read_with(window_cx, |view, _| {
        view.preferences
            .lock()
            .expect("lock preferences")
            .darken_bench_displays()
    }));
    assert!(!supervisor.bench_displays_required());
}

#[gpui::test]
async fn recording_bench_row_label_fits_inside_the_recording_pane_at_rail_width(
    cx: &mut TestAppContext,
) {
    let (_capture, window_cx) = mount(cx, Source::Camera, Supervisor::new(), no_discovery());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1200.), px(1800.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    let recording_pane = window_cx
        .debug_bounds("recording-pane")
        .expect("recording pane");
    let bench_toggle = window_cx
        .debug_bounds("recording-bench-toggle")
        .expect("bench toggle");
    let bench_label = window_cx
        .debug_bounds("labelled-row-label-Darken-bench-displays")
        .expect("bench row label");
    let pane_right = f32::from(recording_pane.origin.x) + f32::from(recording_pane.size.width);
    let pane_bottom = f32::from(recording_pane.origin.y) + f32::from(recording_pane.size.height);
    let label_right = f32::from(bench_label.origin.x) + f32::from(bench_label.size.width);
    let label_bottom = f32::from(bench_label.origin.y) + f32::from(bench_label.size.height);
    assert!(
        f32::from(recording_pane.size.width) <= ui_design::RAIL_DEFAULT_WIDTH + 1.0,
        "recording pane {recording_pane:?} must render at rail width"
    );
    assert!(
        f32::from(bench_label.origin.x) >= f32::from(recording_pane.origin.x)
            && f32::from(bench_label.origin.y) >= f32::from(recording_pane.origin.y)
            && label_right <= pane_right + 1.0
            && label_bottom <= pane_bottom + 1.0,
        "bench row label {bench_label:?} must fit inside recording pane {recording_pane:?}"
    );
    let label_left = f32::from(bench_label.origin.x);
    let label_top = f32::from(bench_label.origin.y);
    let toggle_left = f32::from(bench_toggle.origin.x);
    let toggle_right = toggle_left + f32::from(bench_toggle.size.width);
    let toggle_top = f32::from(bench_toggle.origin.y);
    let toggle_bottom = toggle_top + f32::from(bench_toggle.size.height);
    let overlaps = label_left < toggle_right
        && toggle_left < label_right
        && label_top < toggle_bottom
        && toggle_top < label_bottom;
    assert!(
        !overlaps,
        "bench row label {bench_label:?} must not overlap bench toggle {bench_toggle:?}"
    );
    assert!(
        f32::from(bench_label.size.width) > 0.0 && f32::from(bench_label.size.height) > 0.0,
        "bench row label {bench_label:?} must have visible bounds"
    );
}

#[test]
fn recording_rejection_ending_in_a_period_renders_without_a_double_period() {
    use crate::command_state::{CommandProblem, NoticeSeverity, NoticeTopic};
    let mut state = crate::command_state::CommandState::default();
    state.reject_recording("Recording is blocked until the bench displays are darkened.");
    let problem = state.problem().expect("recording rejection problem");
    let alert = super::command_problem_alert(&problem);
    assert!(
        !alert.message.contains(".."),
        "rendered rejection {:?} must not contain a double period",
        alert.message
    );
    assert_eq!(
        alert.message.as_ref(),
        "Recording is blocked until the bench displays are darkened."
    );
    let direct = super::command_problem_alert(&CommandProblem {
        severity: NoticeSeverity::Failure,
        topic: NoticeTopic::Recording,
        message: "Recording failed.".into(),
    });
    assert!(
        !direct.message.contains(".."),
        "rendered rejection {:?} must not contain a double period",
        direct.message
    );
    assert_eq!(direct.message.as_ref(), "Recording failed.");
}

#[gpui::test]
async fn copy_diagnostics_header_button_copies_without_expanding_details(cx: &mut TestAppContext) {
    let (capture, window_cx) = mount(cx, Source::Camera, Supervisor::new(), no_discovery());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1400.), px(1800.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    let diagnostics_pane = window_cx
        .debug_bounds("shell-diagnostics-pane")
        .expect("diagnostics pane");
    let details_toggle = window_cx
        .debug_bounds("session-details-toggle")
        .expect("session details toggle");
    let header_copy = window_cx
        .debug_bounds("session-diagnostics-copy")
        .expect("diagnostics copy in header");
    assert!(
        f32::from(header_copy.origin.y) >= f32::from(diagnostics_pane.origin.y)
            && f32::from(header_copy.origin.y) < f32::from(details_toggle.origin.y) + 80.0,
        "header copy {header_copy:?} must sit in the diagnostics header beside details toggle {details_toggle:?}"
    );
    assert!(
        window_cx.debug_bounds("session-details-copy").is_none(),
        "panel copy stays hidden while details are collapsed"
    );
    assert!(!capture.read_with(window_cx, |view, _| view.show_session_details));

    window_cx.simulate_click(header_copy.center(), gpui::Modifiers::default());
    let copied = window_cx.update(|_, cx| cx.read_from_clipboard());
    let text = copied
        .and_then(|item| item.text())
        .expect("diagnostics copied to clipboard");
    assert!(
        text.contains("Source:"),
        "copied diagnostics must name the source: {text}"
    );
    assert!(
        text.contains("Phase:"),
        "copied diagnostics must name the phase: {text}"
    );
    assert!(
        text.contains("User guidance") && text.contains("Technical details"),
        "copied diagnostics must separate guidance from technical details: {text}"
    );
    assert!(
        !text.contains("{:?}") && !text.contains("error queue: -222"),
        "copied diagnostics must not be one raw debug dump: {text}"
    );

    window_cx.update(|window, app| window.draw(app).clear(app));
    let details_toggle = window_cx
        .debug_bounds("session-details-toggle")
        .expect("session details toggle after copy");
    window_cx.simulate_click(details_toggle.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(
        window_cx.debug_bounds("session-details-copy").is_some(),
        "panel copy remains when details are expanded"
    );
}

fn preview_view_fixture() -> PreviewView {
    PreviewView {
        bounds: Some(Bounds::new(point(px(0.), px(0.)), size(px(800.), px(600.)))),
        frame_size: Some((400, 300)),
        ..Default::default()
    }
}

fn preview_magnify_commit(
    view: &mut PreviewView,
    shift: bool,
    candidate: Arc<PreviewFrame>,
) -> PreviewPointerRelease {
    assert!(view.begin_pointer((100., 100.), shift, false));
    assert!(view.drag_to((300., 300.)));
    view.end_pointer((300., 300.), Some(candidate))
}

#[test]
fn preview_magnify_sensor_rect_fills_pane_and_centers_rect() {
    let mut view = preview_view_fixture();
    let rect = crate::replay_analysis_ui::SpatialROIFilter {
        x_min: 150,
        y_min: 75,
        x_max_exclusive: 350,
        y_max_exclusive: 225,
    };
    assert!(view.magnify_sensor_rect(rect));
    assert!((view.zoom - 2.0).abs() < 0.01, "zoom {}", view.zoom);
    assert!((view.pan.0 + 200.0).abs() < 0.01, "pan {:?}", view.pan);
    assert!(view.pan.1.abs() < 0.01, "pan {:?}", view.pan);
    let bounds = view.bounds.expect("shell layout test operation");
    let base = view.base_rect(bounds).expect("shell layout test operation");
    let navigated =
        crate::event_view::navigated_rect(base, 800.0, 600.0, view.zoom, view.pan.0, view.pan.1);
    assert!((navigated.x + 600.0).abs() < 0.01, "{navigated:?}");
    assert!((navigated.y + 300.0).abs() < 0.01, "{navigated:?}");
    assert!((navigated.width - 1600.0).abs() < 0.01, "{navigated:?}");
    assert!((navigated.height - 1200.0).abs() < 0.01, "{navigated:?}");
    let scale_x = navigated.width / 400.0;
    let scale_y = navigated.height / 300.0;
    assert!((navigated.x + 150.0 * scale_x).abs() < 0.01);
    assert!((navigated.y + 75.0 * scale_y).abs() < 0.01);
    assert!((navigated.x + 250.0 * scale_x - 400.0).abs() < 0.01);
    assert!((navigated.y + 150.0 * scale_y - 300.0).abs() < 0.01);
}

#[test]
fn preview_magnify_draft_commits_selection_and_freezes_frame() {
    let mut view = preview_view_fixture();
    let candidate = frame(7);
    assert!(view.begin_pointer((100., 100.), true, false));
    assert!(matches!(
        view.pointer,
        PreviewPointerState::MagnifyDraft { .. }
    ));
    assert!(view.selection.is_drafting());
    assert!(view.drag_to((300., 300.)));
    assert_eq!(view.selection.draft(), Some(((100., 100.), (300., 300.))));
    assert_eq!(
        view.end_pointer((300., 300.), Some(candidate.clone())),
        PreviewPointerRelease::MagnifyCommitted
    );
    assert_eq!(view.pointer, PreviewPointerState::Idle);
    assert_eq!(
        view.selection.committed(),
        Some(replay_analysis_ui::SpatialROIFilter {
            x_min: 50,
            y_min: 50,
            x_max_exclusive: 150,
            y_max_exclusive: 150,
        })
    );
    assert!(Arc::ptr_eq(view.frozen_frame.as_ref().expect("shell layout test operation"), &candidate));
    assert!((view.zoom - 3.0).abs() < 0.01, "zoom {}", view.zoom);
    assert!((view.pan.0 - 600.0).abs() < 1.0, "pan {:?}", view.pan);
    assert!((view.pan.1 - 300.0).abs() < 1.0, "pan {:?}", view.pan);
}

#[test]
fn preview_pointer_precedence_and_draft_cancellation() {
    let mut view = preview_view_fixture();
    assert!(view.begin_pointer((100., 100.), false, false));
    assert!(matches!(
        view.pointer,
        PreviewPointerState::MagnifyDraft { .. }
    ));
    assert!(view.cancel_draft_or_clear_selection());
    assert_eq!(view.pointer, PreviewPointerState::Idle);
    assert!(!view.selection.is_drafting());

    view.zoom = 2.0;
    view.clamp();
    assert!(!view.begin_pointer((100., 100.), false, false));
    assert!(matches!(view.pointer, PreviewPointerState::Panning { .. }));
    assert!(view.drag_to((150., 120.)));
    assert!((view.pan.0 - 50.0).abs() < 0.01, "pan {:?}", view.pan);
    assert!((view.pan.1 - 20.0).abs() < 0.01, "pan {:?}", view.pan);
    assert_eq!(
        view.end_pointer((150., 120.), None),
        PreviewPointerRelease::Panning
    );

    assert!(view.begin_pointer((100., 100.), true, false));
    assert!(matches!(
        view.pointer,
        PreviewPointerState::MagnifyDraft { .. }
    ));
    assert_eq!(
        view.end_pointer((102., 101.), None),
        PreviewPointerRelease::MagnifyDraftCancelled
    );
    assert_eq!(view.selection.committed(), None);

    assert!(view.begin_pointer((100., 100.), true, true));
    assert!(matches!(view.pointer, PreviewPointerState::RoiDraft { .. }));
    assert!(view.drag_to((300., 300.)));
    assert!(matches!(
        view.end_pointer((300., 300.), None),
        PreviewPointerRelease::RoiDraft(Some(_))
    ));
    assert_eq!(view.pointer, PreviewPointerState::Idle);
    assert!(!view.selection.is_drafting());
    assert_eq!(view.selection.committed(), None);

    view.reset();
    assert!(view.begin_pointer((100., 100.), false, true));
    assert!(matches!(
        view.pointer,
        PreviewPointerState::MagnifyDraft { .. }
    ));
}

#[test]
fn preview_escape_clears_committed_selection_and_reset_clears_view() {
    let mut view = preview_view_fixture();
    assert_eq!(
        preview_magnify_commit(&mut view, false, frame(9)),
        PreviewPointerRelease::MagnifyCommitted
    );
    assert!(view.has_selection_freeze());
    assert!(view.zoom > 1.0);
    assert!(view.cancel_draft_or_clear_selection());
    assert_eq!(view.selection.committed(), None);
    assert!(view.frozen_frame.is_none());
    assert_eq!(view.pointer, PreviewPointerState::Idle);
    assert_eq!(view.zoom, 1.0);
    assert_eq!(view.pan, (0.0, 0.0));
    assert!(!view.cancel_draft_or_clear_selection());

    assert_eq!(
        preview_magnify_commit(&mut view, true, frame(10)),
        PreviewPointerRelease::MagnifyCommitted
    );
    assert!(view.frozen_frame.is_some());
    assert!(view.cancel_draft_or_clear_selection());
    assert!(view.frozen_frame.is_none());
    assert_eq!(view.zoom, 1.0);
    assert_eq!(view.pan, (0.0, 0.0));
    view.reset();
    assert_eq!(view.zoom, 1.0);
    assert_eq!(view.pan, (0.0, 0.0));
    assert_eq!(view.pointer, PreviewPointerState::Idle);
    assert_eq!(view.selection.committed(), None);
    assert_eq!(view.selection.draft(), None);
    assert!(view.frozen_frame.is_none());
}

#[test]
fn piezo_escape_restores_viewport_from_before_magnify() {
    let mut view = PiezoViewState {
        bounds: Some(Bounds::new(point(px(0.), px(0.)), size(px(800.), px(200.)))),
        frame_start_us: 0,
        frame_end_us: 10_000_000,
        ..Default::default()
    };
    view.begin_pointer(200.0, false);
    view.end_pointer(500.0);
    assert!(view.viewport.zoom() > 1.0);
    assert!(view.has_selection_freeze());
    view.clear_selection();
    assert!(view.restore_viewport_before_magnify());
    assert_eq!(
        view.viewport,
        piezo_graph::PiezoViewport::Live { zoom: 1.0 }
    );
    assert!(!view.restore_viewport_before_magnify());
}

#[gpui::test]
async fn command_palette_bench_search_toggles_darken_and_escape_closes(cx: &mut TestAppContext) {
    cx.update(|app| app.bind_keys(crate::app_menu::key_bindings()));
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor.clone(), no_discovery());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1200.), px(900.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    assert!(window_cx.debug_bounds("command-palette").is_none());
    assert!(!capture.read_with(window_cx, |view, _| view
        .palette_bench_darkening()
        .expect("palette bench darkening")));
    assert!(!supervisor.bench_displays_required());

    press_and_release_keys(window_cx, "cmd-k");
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(
        window_cx.debug_bounds("command-palette").is_some(),
        "cmd-k opens the command palette"
    );
    assert!(window_cx.debug_bounds("palette-entry-0").is_some());
    assert_eq!(
        capture.read_with(window_cx, |view, _| view
            .command_palette
            .as_ref()
            .map(|state| state.query.clone())),
        Some(String::new())
    );

    press_and_release_keys(window_cx, "b e n c h");
    window_cx.update(|window, app| window.draw(app).clear(app));
    let palette_probe = capture.read_with(window_cx, |view, _| {
        view.command_palette.as_ref().map(|state| {
            let palette_entries = view
                .palette_entries_for(state)
                .expect("palette entries");
            (
                state.query.clone(),
                state
                    .selected_entry(&palette_entries)
                    .map(|entry| entry.action),
            )
        })
    });
    assert_eq!(
        palette_probe,
        Some((
            "bench".to_owned(),
            Some(crate::command_palette::PaletteAction::ToggleBenchDisplays)
        ))
    );
    assert!(
        window_cx.debug_bounds("palette-entry-0").is_some(),
        "Darken bench displays entry is present for the bench query"
    );
    assert!(
        window_cx.debug_bounds("palette-entry-1").is_some(),
        "Bench settings group entry follows the Darken entry"
    );

    press_and_release_keys(window_cx, "enter");
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(capture.read_with(window_cx, |view, _| view.command_palette.is_none()));
    assert!(window_cx.debug_bounds("command-palette").is_none());
    assert!(capture.read_with(window_cx, |view, _| view
        .palette_bench_darkening()
        .expect("palette bench darkening")));
    assert!(
        supervisor.bench_displays_required(),
        "activating Darken bench displays requires bench displays in the supervisor"
    );

    press_and_release_keys(window_cx, "cmd-k");
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(window_cx.debug_bounds("command-palette").is_some());

    press_and_release_keys(window_cx, "escape");
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(capture.read_with(window_cx, |view, _| view.command_palette.is_none()));
    assert!(window_cx.debug_bounds("command-palette").is_none());
    assert!(window_cx.debug_bounds("palette-entry-0").is_none());
}

#[gpui::test]
async fn recording_auto_setup_toggle_flips_sections_syncs_supervisor_and_fits_rail_width(
    cx: &mut TestAppContext,
) {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor.clone(), no_discovery());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1200.), px(1800.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    assert_eq!(
        supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::None
    );
    assert!(
        window_cx
            .debug_bounds("recording-auto-wavegen-toggle")
            .is_none()
    );

    let auto_setup_toggle = window_cx
        .debug_bounds("recording-auto-setup-toggle")
        .expect("auto setup toggle");
    window_cx.simulate_click(auto_setup_toggle.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));

    assert_eq!(
        supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::Both
    );
    let recording_pane = window_cx
        .debug_bounds("recording-pane")
        .expect("recording pane");
    let pane_right = f32::from(recording_pane.origin.x) + f32::from(recording_pane.size.width);
    assert!(
        f32::from(recording_pane.size.width) <= ui_design::RAIL_DEFAULT_WIDTH + 1.0,
        "recording pane {recording_pane:?} must stay within rail width"
    );
    for selector in [
        "labelled-row-label-Auto-setup-bench",
        "labelled-row-label-Auto-connect-EVK4",
        "labelled-row-label-Pre-calibrate-pixels",
        "labelled-row-label-Wavegen-33521A",
        "labelled-row-label-Scope-DSO-X-2024A",
    ] {
        let label = window_cx
            .debug_bounds(selector)
            .expect("expected debug bounds for selector");
        let label_right = f32::from(label.origin.x) + f32::from(label.size.width);
        assert!(
            f32::from(label.origin.x) >= f32::from(recording_pane.origin.x)
                && label_right <= pane_right,
            "row label {selector} {label:?} must stay inside recording pane {recording_pane:?}"
        );
    }

    let scope_toggle = window_cx
        .debug_bounds("recording-auto-scope-toggle")
        .expect("scope toggle");
    window_cx.simulate_click(scope_toggle.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(
        supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::WavegenOnly
    );

    let wavegen_toggle = window_cx
        .debug_bounds("recording-auto-wavegen-toggle")
        .expect("wavegen toggle");
    window_cx.simulate_click(wavegen_toggle.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(
        supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::None
    );

    let master_after = window_cx
        .debug_bounds("recording-auto-setup-toggle")
        .expect("master toggle after enabling");
    window_cx.simulate_click(master_after.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(!capture.read_with(window_cx, |view, _| view
        .palette_auto_setup_bench()
        .expect("palette auto setup bench")));
    assert!(
        window_cx
            .debug_bounds("recording-auto-wavegen-toggle")
            .is_none()
    );
}

#[gpui::test]
async fn camera_auto_connect_section_toggle_gates_startup_auto_connect(cx: &mut TestAppContext) {
    let supervisor = Supervisor::new();
    let discovery = fake_discovery(vec![fixture_camera(
        "Prophesee EVK4 HD",
        Some("00050123"),
        true,
    )]);
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor.clone(), discovery);
    capture.update(window_cx, |view, _| {
        let mut prefs = view
            .preferences
            .lock()
            .expect("lock preferences");
        *prefs = prefs
            .changed(settings::SettingsChanges {
                auto_setup_camera_connect: Some(false),
                ..Default::default()
            })
            .expect("disable auto connect");
    });
    capture.update(window_cx, |view, cx| {
        view.start_camera_discovery(cx);
    });
    window_cx.run_until_parked();

    assert_eq!(
        supervisor.snapshot().phase,
        Phase::Idle,
        "camera must not auto-start on launch when auto_setup_camera_connect is false"
    );
    assert!(
        capture.read_with(window_cx, |view, _| {
            matches!(
                view.camera_discovery.state(),
                crate::camera_discovery::CameraDiscoveryState::Detected(cameras) if cameras.len() == 1
            )
        }),
        "discovery still surfaces the detected EVK4 for manual connection"
    );
}

#[gpui::test]
async fn mounted_auto_connect_attempt_resolves_when_snapshot_switches_source_or_ends(
    cx: &mut TestAppContext,
) {
    let supervisor = Supervisor::new();
    let discovery = fake_discovery(vec![fixture_camera("Workshop Camera", Some("SN-42"), true)]);
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor, discovery);
    capture.update(window_cx, |view, cx| {
        let generation = view.camera_discovery.begin_search();
        assert!(view.camera_discovery.finish(
            generation,
            Ok(vec![
                fixture_camera("Workshop Camera", Some("SN-42"), true,)
            ])
        ));
        let decision = view.camera_discovery.update_auto_connect_at(
            crate::camera_discovery::CameraAvailability::Available,
            std::time::Instant::now(),
        );
        assert!(matches!(
            decision,
            crate::camera_discovery::AutoConnectDecision::Connect(_)
        ));
        assert!(
            view.camera_discovery
                .connecting_auto_connect_generation()
                .is_some()
        );

        let synthetic = active_snapshot(Source::Synthetic, 1);
        view.reconcile_camera_auto_connect_with_snapshot(&synthetic, cx);
        assert_eq!(
            view.camera_discovery.connecting_auto_connect_generation(),
            None
        );

        view.camera_discovery.reset_auto_connect_attempt();
        let decision = view.camera_discovery.update_auto_connect_at(
            crate::camera_discovery::CameraAvailability::Available,
            std::time::Instant::now(),
        );
        assert!(matches!(
            decision,
            crate::camera_discovery::AutoConnectDecision::Connect(_)
        ));
        let completed_camera = Snapshot {
            phase: Phase::Completed,
            source: Some(Source::Camera),
            ..Snapshot::default()
        };
        view.reconcile_camera_auto_connect_with_snapshot(&completed_camera, cx);
        assert_eq!(
            view.camera_discovery.connecting_auto_connect_generation(),
            None
        );
        assert_eq!(
            view.camera_discovery
                .auto_connect_failure_tracking_generation(),
            None
        );
        assert!(
            view.camera_discovery
                .auto_connect_retry_deadline()
                .is_some()
        );
        let synthetic_after_failure = active_snapshot(Source::Synthetic, 2);
        view.reconcile_camera_auto_connect_with_snapshot(&synthetic_after_failure, cx);
        assert!(
            view.camera_discovery
                .auto_connect_retry_deadline()
                .is_none()
        );
        assert!(view.camera_discovery.auto_connect_retry_wake().is_none());
    });
}

#[gpui::test]
async fn command_palette_auto_setup_bench_toggles_master_setting(cx: &mut TestAppContext) {
    cx.update(|app| app.bind_keys(crate::app_menu::key_bindings()));
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor.clone(), no_discovery());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1200.), px(900.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    assert!(!capture.read_with(window_cx, |view, _| view
        .palette_auto_setup_bench()
        .expect("palette auto setup bench")));
    assert_eq!(
        supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::None
    );

    press_and_release_keys(window_cx, "cmd-k");
    window_cx.update(|window, app| window.draw(app).clear(app));
    press_and_release_keys(window_cx, "a u t o");
    window_cx.update(|window, app| window.draw(app).clear(app));
    let selected_action = capture.read_with(window_cx, |view, _| {
        view.command_palette.as_ref().and_then(|state| {
            let entries = view
                .palette_entries_for(state)
                .expect("palette entries");
            state.selected_entry(&entries).map(|entry| entry.action)
        })
    });
    assert_eq!(
        selected_action,
        Some(crate::command_palette::PaletteAction::ToggleAutoSetupBench)
    );

    press_and_release_keys(window_cx, "enter");
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(capture.read_with(window_cx, |view, _| view
        .palette_auto_setup_bench()
        .expect("palette auto setup bench")));
    assert_eq!(
        supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::Both
    );
}

#[gpui::test]
async fn recording_rejection_uses_overlay_notifications_without_layout_shift_or_duplicates(
    cx: &mut TestAppContext,
) {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor.clone(), no_discovery());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1200.), px(900.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));
    let regions = [
        "capture-toolbar",
        "shell-center",
        "shell-left-rail",
        "shell-right-rail",
        "preview-card",
        "recording-pane",
    ];
    let baseline = layout_snapshot(window_cx, &regions);
    capture.update(window_cx, |view, cx| {
        view.command_state
            .reject_recording("Recording is blocked until the bench displays are darkened.");
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    assert!(window_cx.debug_bounds("urgent-banner").is_none());
    assert!(window_cx.debug_bounds("diagnostics-alert").is_none());
    assert!(
        window_cx.debug_bounds("recording-blocked-alert").is_none(),
        "right rail must not duplicate the overlay notification"
    );
    let tray = window_cx
        .debug_bounds("notification-tray")
        .expect("overlay notification tray");
    let alert = window_cx
        .debug_bounds("diagnostics-command-alert")
        .expect("command rejection alert in the tray");
    let dismiss = window_cx
        .debug_bounds("diagnostics-command-alert-dismiss")
        .expect("alert dismiss control");
    assert!(window_cx.debug_bounds("notification-tray-list").is_some());
    assert!(f32::from(alert.size.width) > 0.0 && f32::from(alert.size.height) > 0.0);
    let rem = f32::from(ui_design::rem_size_for_width(1200.0));
    assert!(
        f32::from(tray.size.width) <= ui_design::NOTIFICATION_TRAY_WIDTH_REM * rem + 1.0,
        "tray {tray:?} must respect its bounded width token"
    );
    assert!(
        f32::from(tray.size.height) <= ui_design::NOTIFICATION_TRAY_MAX_HEIGHT_REM * rem + 1.0,
        "tray {tray:?} must respect its bounded height token"
    );
    assert!(f32::from(tray.origin.x) >= 0.0 && f32::from(tray.origin.y) >= 0.0);
    assert!(
        f32::from(tray.origin.x) + f32::from(tray.size.width) <= 1200.0 + 0.5
            && f32::from(tray.origin.y) + f32::from(tray.size.height) <= 900.0 + 0.5,
        "tray {tray:?} must stay inside the workspace window"
    );
    assert!(
        f32::from(tray.size.width) < 600.0 && f32::from(tray.size.height) < 700.0,
        "tray must be a bounded overlay, not a backdrop"
    );
    assert!(f32::from(dismiss.size.width) > 0.0 && f32::from(dismiss.size.height) > 0.0);
    assert_layout_unchanged(&baseline, &layout_snapshot(window_cx, &regions));

    let outside = window_cx
        .debug_bounds("recording-auto-connect-toggle")
        .expect("control outside the tray");
    let auto_connect_before = capture.read_with(window_cx, |view, _| {
        view.preferences
            .lock()
            .expect("lock preferences")
            .auto_setup_camera_connect()
    });
    window_cx.simulate_click(outside.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    let auto_connect_after = capture.read_with(window_cx, |view, _| {
        view.preferences
            .lock()
            .expect("lock preferences")
            .auto_setup_camera_connect()
    });
    assert_ne!(
        auto_connect_before, auto_connect_after,
        "the overlay must not block controls outside its bounds"
    );
    assert_layout_unchanged(&baseline, &layout_snapshot(window_cx, &regions));

    let dismiss = window_cx
        .debug_bounds("diagnostics-command-alert-dismiss")
        .expect("dismiss control after outside interaction");
    window_cx.simulate_click(dismiss.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(capture.read_with(window_cx, |view, _| {
        view.dismissed_notifications
            .is_dismissed(super::NotificationKind::CommandProblem)
    }));
    assert!(
        window_cx
            .debug_bounds("diagnostics-command-alert")
            .is_none()
    );
    assert!(window_cx.debug_bounds("notification-tray").is_none());
    assert_layout_unchanged(&baseline, &layout_snapshot(window_cx, &regions));

    capture.update(window_cx, |view, cx| {
        view.settings_load_warning = Some("Settings fixture".into());
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(window_cx.debug_bounds("settings-warning").is_some());
    assert!(window_cx.debug_bounds("settings-warning-dismiss").is_some());
    assert_layout_unchanged(&baseline, &layout_snapshot(window_cx, &regions));
    let settings_dismiss = window_cx
        .debug_bounds("settings-warning-dismiss")
        .expect("settings dismiss control");
    window_cx.simulate_click(settings_dismiss.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(window_cx.debug_bounds("settings-warning").is_none());
    assert!(window_cx.debug_bounds("notification-tray").is_none());
    assert_layout_unchanged(&baseline, &layout_snapshot(window_cx, &regions));
}

#[gpui::test]
async fn optional_missing_piezo_warning_stays_in_status_without_overlay_or_duplicate_alerts(
    cx: &mut TestAppContext,
) {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let snapshot = Snapshot {
        phase: Phase::Running,
        source: Some(Source::Camera),
        camera_ready: true,
        diagnostics: Some(diagnostics_fixture(
            capture_protocol::PiezoDiagnostics {
                phase: Some(capture_protocol::wire::PiezoPhase::Absent),
                port: None,
                message: Some("No piezo serial device is available on USB.".into()),
                samples_received: None,
            },
            None,
        )),
        frame: Some(frame(1)),
        ..Snapshot::default()
    };
    let _control = supervisor.install_test_control_channel(snapshot);
    let (_capture, window_cx) = mount(cx, Source::Camera, supervisor, no_discovery());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1200.), px(900.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    assert!(window_cx.debug_bounds("urgent-banner").is_none());
    assert!(window_cx.debug_bounds("notification-tray").is_none());
    assert!(window_cx.debug_bounds("diagnostics-piezo-alert").is_none());
    assert!(window_cx.debug_bounds("diagnostics-bench-alert").is_none());
    assert!(window_cx.debug_bounds("recording-blocked-alert").is_none());
    assert!(window_cx.debug_bounds("apparatus-piezo-contact").is_some());
    assert!(window_cx.debug_bounds("apparatus-wavegen").is_some());
    assert!(window_cx.debug_bounds("apparatus-scope").is_some());
    assert!(window_cx.debug_bounds("bench-piezo-pane").is_some());
    assert!(window_cx.debug_bounds("reconnect-piezo").is_some());
}

#[gpui::test]
async fn piezo_failure_renders_once_in_overlay_tray_and_dismisses(cx: &mut TestAppContext) {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let snapshot = Snapshot {
        phase: Phase::Running,
        source: Some(Source::Camera),
        camera_ready: true,
        diagnostics: Some(diagnostics_fixture(
            capture_protocol::PiezoDiagnostics {
                phase: Some(capture_protocol::wire::PiezoPhase::Failed),
                port: None,
                message: Some("piezo port permission denied".into()),
                samples_received: None,
            },
            None,
        )),
        frame: Some(frame(1)),
        ..Snapshot::default()
    };
    let _control = supervisor.install_test_control_channel(snapshot);
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor, no_discovery());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1200.), px(900.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    assert!(window_cx.debug_bounds("urgent-banner").is_none());
    assert!(window_cx.debug_bounds("diagnostics-alert").is_none());
    assert!(window_cx.debug_bounds("notification-tray").is_some());
    assert!(window_cx.debug_bounds("diagnostics-piezo-alert").is_some());
    assert!(window_cx.debug_bounds("recording-blocked-alert").is_none());
    assert!(window_cx.debug_bounds("apparatus-piezo-contact").is_some());
    let dismiss = window_cx
        .debug_bounds("diagnostics-piezo-alert-dismiss")
        .expect("piezo dismiss control");
    window_cx.simulate_click(dismiss.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(capture.read_with(window_cx, |view, _| {
        view.dismissed_notifications
            .is_dismissed(super::NotificationKind::PiezoContact)
    }));
    assert!(window_cx.debug_bounds("diagnostics-piezo-alert").is_none());
    assert!(window_cx.debug_bounds("notification-tray").is_none());
    assert!(window_cx.debug_bounds("apparatus-piezo-contact").is_some());
}

#[gpui::test]
async fn scrolling_technical_details_does_not_move_right_rail_or_diagnostics(
    cx: &mut TestAppContext,
) {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let snapshot = Snapshot {
        phase: Phase::Running,
        source: Some(Source::Camera),
        camera_ready: true,
        diagnostics: Some(diagnostics_fixture(
            capture_protocol::PiezoDiagnostics::default(),
            None,
        )),
        frame: Some(frame(1)),
        ..Snapshot::default()
    };
    let _control = supervisor.install_test_control_channel(snapshot);
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor, no_discovery());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1200.), px(700.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    capture.update(window_cx, |view, cx| {
        view.show_session_details = true;
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    let right_rail_before = window_cx
        .debug_bounds("shell-right-rail")
        .expect("right rail");
    let diagnostics_before_outer_scroll = window_cx
        .debug_bounds("shell-diagnostics-pane")
        .expect("diagnostics pane");
    let recording_pane = window_cx
        .debug_bounds("recording-pane")
        .expect("recording pane");
    let outer_point = gpui::point(
        recording_pane.origin.x + px(4.),
        recording_pane.origin.y + px(4.),
    );
    window_cx.simulate_mouse_move(outer_point, None, gpui::Modifiers::default());
    window_cx.simulate_event(gpui::ScrollEvent {
        position: outer_point,
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-3000.))),
        modifiers: Default::default(),
        touch_phase: gpui::TouchPhase::Moved,
        source: gpui::ScrollSource::Pointer,
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    assert_layout_unchanged(
        &[("shell-right-rail", right_rail_before)],
        &layout_snapshot(window_cx, &["shell-right-rail"]),
    );
    let rail = window_cx
        .debug_bounds("shell-right-rail")
        .expect("right rail after outer scroll");
    let diagnostics = window_cx
        .debug_bounds("shell-diagnostics-pane")
        .expect("diagnostics pane after outer scroll");
    let technical = window_cx
        .debug_bounds("session-technical-details")
        .expect("technical details");
    let details_toggle = window_cx
        .debug_bounds("session-details-toggle")
        .expect("session details toggle");
    let content_before = window_cx
        .debug_bounds("session-technical-details-content")
        .expect("technical details content");
    assert!(
        (f32::from(diagnostics.origin.y) - f32::from(diagnostics_before_outer_scroll.origin.y))
            .abs()
            > 1.0,
        "outer rail scroll must be exercised before checking containment: before {diagnostics_before_outer_scroll:?}, after {diagnostics:?}"
    );
    assert!(
        f32::from(technical.origin.y) >= f32::from(rail.origin.y) - 0.5
            && f32::from(technical.origin.y) + f32::from(technical.size.height)
                <= f32::from(rail.origin.y) + f32::from(rail.size.height) + 1.0,
        "technical details {technical:?} must be visible inside right rail {rail:?}"
    );
    let before_inner = vec![
        ("shell-right-rail", rail),
        ("shell-diagnostics-pane", diagnostics),
        ("session-details-toggle", details_toggle),
    ];
    let technical_point = technical.center();
    window_cx.simulate_mouse_move(technical_point, None, gpui::Modifiers::default());
    window_cx.simulate_event(gpui::ScrollEvent {
        position: technical_point,
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-120.))),
        modifiers: Default::default(),
        touch_phase: gpui::TouchPhase::Moved,
        source: gpui::ScrollSource::Pointer,
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    let content_after = window_cx
        .debug_bounds("session-technical-details-content")
        .expect("technical details content after scroll");
    assert!(
        f32::from(content_after.origin.y) < f32::from(content_before.origin.y) - 1.0,
        "technical details must scroll locally: before {content_before:?}, after {content_after:?}"
    );
    assert_layout_unchanged(
        &before_inner,
        &layout_snapshot(
            window_cx,
            &[
                "shell-right-rail",
                "shell-diagnostics-pane",
                "session-details-toggle",
            ],
        ),
    );
}

#[gpui::test]
async fn focus_mode_shows_one_exit_control_and_preserves_escape_and_cycle_keys(
    cx: &mut TestAppContext,
) {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let _control = supervisor.install_test_control_channel(active_snapshot(Source::Camera, 1));
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor, no_discovery());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1200.), px(1600.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    capture.update(window_cx, |view, cx| {
        view.preview_view.borrow_mut().frozen_frame = Some(frame(5));
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(window_cx.debug_bounds("preview-frozen-hint").is_some());
    let focus_toggle = window_cx
        .debug_bounds("preview-focus-toggle")
        .expect("focus toggle");
    window_cx.simulate_click(focus_toggle.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(capture.read_with(window_cx, |view, _| view.preview_focus_mode));
    assert!(window_cx.debug_bounds("preview-focus-exit").is_some());
    assert!(
        window_cx.debug_bounds("preview-frozen-hint").is_none(),
        "focus mode must show a single exit affordance"
    );
    assert!(window_cx.debug_bounds("preview-focus-toggle").is_none());

    let focus_exit = window_cx
        .debug_bounds("preview-focus-exit")
        .expect("focus exit control");
    window_cx.simulate_click(focus_exit.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(!capture.read_with(window_cx, |view, _| view.preview_focus_mode));
    assert!(window_cx.debug_bounds("preview-focus-exit").is_none());
    assert!(window_cx.debug_bounds("preview-frozen-hint").is_some());

    capture.update(window_cx, |view, cx| {
        view.preview_view.borrow_mut().frozen_frame = None;
        cx.notify();
    });
    let focus_toggle = window_cx
        .debug_bounds("preview-focus-toggle")
        .expect("focus toggle after exiting");
    window_cx.simulate_click(focus_toggle.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    let preview_focus = capture.read_with(window_cx, |view, _| view.preview_focus_handle.clone());
    window_cx.update(|window, app| preview_focus.focus(window, app));
    press_and_release_keys(window_cx, "escape");
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(!capture.read_with(window_cx, |view, _| view.preview_focus_mode));

    let focus_toggle = window_cx
        .debug_bounds("preview-focus-toggle")
        .expect("focus toggle for view cycling");
    window_cx.simulate_click(focus_toggle.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.update(|window, app| preview_focus.focus(window, app));
    press_and_release_keys(window_cx, "c");
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(
        capture.read_with(window_cx, |view, _| view.centre_view),
        super::CentreView::Split
    );

    capture.update(window_cx, |view, cx| {
        view.preview_view.borrow_mut().frozen_frame = Some(frame(6));
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(window_cx.debug_bounds("preview-focus-exit").is_some());
    assert!(window_cx.debug_bounds("preview-frozen-hint").is_none());
    window_cx.update(|window, app| preview_focus.focus(window, app));
    press_and_release_keys(window_cx, "escape");
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(
        capture.read_with(window_cx, |view, _| view.preview_focus_mode),
        "first Escape clears the frozen selection before exiting focus mode"
    );
    assert!(capture.read_with(window_cx, |view, _| {
        view.preview_view.borrow().frozen_frame.is_none()
    }));
    assert!(window_cx.debug_bounds("preview-focus-exit").is_some());
    press_and_release_keys(window_cx, "escape");
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(!capture.read_with(window_cx, |view, _| view.preview_focus_mode));
}

#[gpui::test]
async fn top_bar_shows_all_apparatus_status_droplets_inside_toolbar(cx: &mut TestAppContext) {
    let (_capture, window_cx) = mount(cx, Source::Camera, Supervisor::new(), no_discovery());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1_000.), px(900.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));
    let toolbar = window_cx
        .debug_bounds("capture-toolbar")
        .expect("capture toolbar");
    for id in [
        "apparatus-evk4-preview",
        "apparatus-piezo-contact",
        "apparatus-wavegen",
        "apparatus-scope",
    ] {
        let bounds = window_cx
            .debug_bounds(id)
            .expect("missing apparatus status droplet");
        assert!(
            f32::from(bounds.origin.y) >= f32::from(toolbar.origin.y) - 1.0
                && f32::from(bounds.origin.y) + f32::from(bounds.size.height)
                    <= f32::from(toolbar.origin.y) + f32::from(toolbar.size.height) + 1.0,
            "apparatus droplet {id} {bounds:?} must stay inside toolbar {toolbar:?}"
        );
        assert!(
            f32::from(bounds.size.height) <= 48.0,
            "apparatus droplet {id} {bounds:?} must stay compact"
        );
    }
}

#[gpui::test]
async fn urgent_apparatus_error_stays_compact_and_shows_popover_to_the_right_on_hover(
    cx: &mut TestAppContext,
) {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let diagnostics = diagnostics_fixture(
        capture_protocol::PiezoDiagnostics {
            phase: Some(capture_protocol::wire::PiezoPhase::Failed),
            port: None,
            message: Some("piezo port permission denied".into()),
            samples_received: None,
        },
        None,
    );
    let snapshot = Snapshot {
        phase: Phase::Running,
        source: Some(Source::Camera),
        camera_ready: true,
        diagnostics: Some(diagnostics),
        frame: Some(frame(1)),
        ..Snapshot::default()
    };
    let _control = supervisor.install_test_control_channel(snapshot);
    let (_capture, window_cx) = mount(cx, Source::Camera, supervisor, no_discovery());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1_000.), px(900.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));
    let toolbar = window_cx
        .debug_bounds("capture-toolbar")
        .expect("capture toolbar");
    let droplet = window_cx
        .debug_bounds("apparatus-piezo-contact")
        .expect("piezo status droplet");
    assert!(
        f32::from(droplet.size.height) < 48.0,
        "urgent droplet {droplet:?} must stay compact in normal flow"
    );
    assert!(
        window_cx
            .debug_bounds("apparatus-piezo-contact-popover")
            .is_none(),
        "popover is hidden until the droplet is hovered"
    );
    assert!(
        window_cx
            .debug_bounds("apparatus-piezo-contact-error")
            .is_none(),
        "full error text lives in the popover and banner, not inline in the toolbar"
    );
    let toolbar_height = f32::from(toolbar.size.height);

    window_cx.simulate_mouse_move(droplet.center(), None, gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));
    let toolbar_after = window_cx
        .debug_bounds("capture-toolbar")
        .expect("capture toolbar after hover");
    assert!(
        (f32::from(toolbar_after.size.height) - toolbar_height).abs() <= 1.0,
        "hover popover must not reflow the toolbar: before {toolbar_height}, after {}",
        f32::from(toolbar_after.size.height)
    );
    let popover = window_cx
        .debug_bounds("apparatus-piezo-contact-popover")
        .expect("piezo details popover");
    let error = window_cx
        .debug_bounds("apparatus-piezo-contact-error")
        .expect("piezo error text in popover");
    let droplet_left = f32::from(droplet.origin.x);
    let popover_right = f32::from(popover.origin.x) + f32::from(popover.size.width);
    assert!(
        popover_right <= droplet_left + 1.0,
        "right-column details popover {popover:?} must open to the left of droplet {droplet:?}"
    );
    assert!(
        f32::from(popover.origin.x) >= 0.0,
        "details popover {popover:?} must stay inside the window"
    );
    assert!(
        f32::from(error.origin.x) >= f32::from(popover.origin.x) - 1.0
            && f32::from(error.origin.x) + f32::from(error.size.width)
                <= f32::from(popover.origin.x) + f32::from(popover.size.width) + 1.0,
        "error text {error:?} must fit inside popover {popover:?}"
    );
    assert!(
        f32::from(popover.size.width)
            <= ui_design::STATUS_DROPLET_POPOVER_MAX_WIDTH_REM * 16.0 + 1.0,
        "popover {popover:?} must respect its maximum width"
    );

    window_cx.simulate_mouse_move(
        gpui::point(px(995.), px(895.)),
        None,
        gpui::Modifiers::default(),
    );
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(
        window_cx
            .debug_bounds("apparatus-piezo-contact-popover")
            .is_none(),
        "popover closes when hover ends"
    );
}

#[gpui::test]
async fn event_details_foreground_representative_window_and_sparkline(cx: &mut TestAppContext) {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let window = capture_protocol::RepresentativeEventWindowDiagnostics {
        bucket_duration_us: 200_000,
        window_duration_us: 400_000,
        total_events: 42,
        positive_events: 30,
        negative_events: 12,
        total_rate_hz: 105_000.0,
        positive_rate_hz: 75_000.0,
        negative_rate_hz: 30_000.0,
        buckets: vec![
            capture_protocol::RepresentativeEventWindowBucketDiagnostics {
                start_us: 200_000,
                total_events: 20,
                positive_events: 14,
                negative_events: 6,
            },
            capture_protocol::RepresentativeEventWindowBucketDiagnostics {
                start_us: 400_000,
                total_events: 22,
                positive_events: 16,
                negative_events: 6,
            },
        ],
    };
    let snapshot = Snapshot {
        phase: Phase::Running,
        source: Some(Source::Camera),
        camera_ready: true,
        diagnostics: Some(diagnostics_fixture(
            capture_protocol::PiezoDiagnostics::default(),
            Some(window),
        )),
        frame: Some(frame(1)),
        ..Snapshot::default()
    };
    let _control = supervisor.install_test_control_channel(snapshot);
    let (_capture, window_cx) = mount(cx, Source::Camera, supervisor, no_discovery());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1_200.), px(900.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));
    for id in [
        "event-window-rate",
        "event-window-span",
        "event-window-on",
        "event-window-off",
        "event-window-total",
        "event-window-sparkline",
    ] {
        assert!(
            window_cx.debug_bounds(id).is_some(),
            "event details must render {id}"
        );
    }
}

#[gpui::test]
async fn piezo_metrics_render_quantile_band_from_frame_buckets(cx: &mut TestAppContext) {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let piezo_frame = Arc::new(crate::piezo_graph::PiezoSignalFrame {
        sequence: 1,
        window_start_us: 0,
        window_end_us: 10_000,
        buckets: vec![crate::piezo_graph::PiezoBucket {
            start_us: 0,
            min_mv: 10.0,
            q1_mv: 20.0,
            median_mv: 30.0,
            q3_mv: 40.0,
            max_mv: 50.0,
            samples: 100,
        }],
        stats: crate::piezo_graph::PiezoSignalStats {
            median_mv: 30.0,
            min_mv: 10.0,
            max_mv: 50.0,
            samples: 100,
            duration_s: 0.01,
        },
        onsets: Vec::new(),
    });
    let snapshot = Snapshot {
        phase: Phase::Running,
        source: Some(Source::Camera),
        camera_ready: true,
        diagnostics: Some(diagnostics_fixture(
            capture_protocol::PiezoDiagnostics {
                phase: Some(capture_protocol::wire::PiezoPhase::Streaming),
                port: Some("/dev/cu.usbmodem1".into()),
                message: None,
                samples_received: Some(100),
            },
            None,
        )),
        frame: Some(frame(1)),
        piezo_frame: Some(piezo_frame),
        ..Snapshot::default()
    };
    let _control = supervisor.install_test_control_channel(snapshot);
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor, no_discovery());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1_200.), px(900.)));
    capture.update(window_cx, |view, cx| {
        view.centre_view = crate::CentreView::Split;
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(window_cx.debug_bounds("piezo-metrics").is_some());
    assert!(window_cx.debug_bounds("piezo-quantile-band").is_some());
    assert!(window_cx.debug_bounds("piezo-median").is_some());
}

#[gpui::test]
async fn recheck_usb_button_retries_bench_instruments_without_sticky_status(
    cx: &mut TestAppContext,
) {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor.clone(), no_discovery());
    capture.update(window_cx, |view, _| {
        {
            let mut preferences = view
                .preferences
                .lock()
                .expect("lock preferences");
            *preferences = preferences
                .changed(settings::SettingsChanges {
                    auto_setup_bench: Some(true),
                    auto_setup_wavegen: Some(true),
                    auto_setup_scope: Some(true),
                    ..Default::default()
                })
                .expect("enable bench auto setup");
        }
        view.sync_bench_setup().expect("sync bench setup");
        view.status = "Bench fixture".into();
    });
    assert_eq!(
        supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::Both
    );
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1200.), px(1800.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    let recheck = window_cx
        .debug_bounds("recheck-usb-bench")
        .expect("Recheck USB button");
    window_cx.simulate_click(recheck.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(
        supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::Both
    );
    assert_eq!(
        capture.read_with(window_cx, |view, _| view.status.clone()),
        "Bench fixture"
    );
    assert!(window_cx.debug_bounds("recording-warning-alert").is_none());
}

#[gpui::test]
async fn needle_view_renders_integrated_panels_and_exploded_toggle(cx: &mut TestAppContext) {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor, no_discovery());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1_200.), px(900.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    let needle_tab = window_cx
        .debug_bounds("centre-view-needle")
        .expect("needle centre view button");
    window_cx.simulate_click(needle_tab.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(
        capture.read_with(window_cx, |view, _| view.centre_view),
        super::CentreView::Needle
    );
    assert!(window_cx.debug_bounds("event-image").is_none());
    assert!(window_cx.debug_bounds("piezo-contact-view").is_none());
    assert!(window_cx.debug_bounds("event-details").is_none());
    assert!(window_cx.debug_bounds("piezo-metrics").is_none());
    for id in [
        "needle-view",
        "needle-view-exploded-toggle",
        "needle-canvas",
        "needle-waveform-canvas",
        "needle-soft-limit-min",
        "needle-soft-limit-max",
        "needle-calibration-panel",
        "needle-calibration-point-a",
        "needle-calibration-point-b",
        "needle-calibration-capture-a",
        "needle-calibration-capture-b",
        "needle-calibration-graph",
        "needle-read-ch3",
        "needle-freeze-indicator",
    ] {
        assert!(
            window_cx.debug_bounds(id).is_some(),
            "integrated needle view must render {id}"
        );
    }

    let toggle = window_cx
        .debug_bounds("needle-view-exploded-toggle")
        .expect("exploded view toggle");
    window_cx.simulate_click(toggle.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(capture.read_with(window_cx, |view, _| {
        view.piezo_view.borrow().needle.borrow().is_exploded()
    }));
    for id in [
        "needle-drive-pane",
        "needle-amplifier-pane",
        "needle-mechanics-pane",
        "needle-lvdt-pane",
        "drive-waveform-canvas",
        "lvdt-waveform-canvas",
        "needle-canvas",
        "needle-calibration-panel",
        "needle-calibration-graph",
        "needle-read-ch3",
    ] {
        assert!(
            window_cx.debug_bounds(id).is_some(),
            "exploded needle view must render {id}"
        );
    }
    assert!(window_cx.debug_bounds("needle-waveform-canvas").is_none());

    let toggle = window_cx
        .debug_bounds("needle-view-exploded-toggle")
        .expect("exploded view toggle after expansion");
    window_cx.simulate_click(toggle.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(
        window_cx.debug_bounds("needle-waveform-canvas").is_some(),
        "integrated waveform canvas returns after collapsing exploded view"
    );
}

#[gpui::test]
async fn needle_view_stays_inside_minimum_window_size(cx: &mut TestAppContext) {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor, no_discovery());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(
        handle,
        gpui::size(px(ui_design::MIN_WIDTH), px(ui_design::MIN_HEIGHT)),
    );
    capture.update(window_cx, |view, cx| {
        view.centre_view = crate::CentreView::Needle;
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));
    for selector in [
        "needle-view",
        "needle-canvas",
        "needle-waveform-canvas",
        "needle-calibration-graph",
        "needle-soft-limit-min",
        "needle-soft-limit-max",
    ] {
        let bounds = window_cx
            .debug_bounds(selector)
            .expect("rendered needle region at minimum size");
        let right = f32::from(bounds.origin.x) + f32::from(bounds.size.width);
        assert!(
            f32::from(bounds.origin.x) >= 0.0 && right <= ui_design::MIN_WIDTH + 0.5,
            "needle region {selector} escapes the minimum window width: {bounds:?}"
        );
    }
}

#[gpui::test]
async fn recording_toggle_rows_omit_helper_descriptions(cx: &mut TestAppContext) {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let (_capture, window_cx) = mount(cx, Source::Camera, supervisor, no_discovery());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1_200.), px(1_800.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));
    for selector in [
        "recording-auto-setup-toggle",
        "recording-auto-connect-toggle",
        "recording-bench-toggle",
        "recording-voice-toggle",
    ] {
        assert!(
            window_cx.debug_bounds(selector).is_some(),
            "recording pane must keep toggle {selector}"
        );
    }
}

#[gpui::test]
async fn event_window_tiles_form_two_equal_columns_with_full_width_total(cx: &mut TestAppContext) {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let window = capture_protocol::RepresentativeEventWindowDiagnostics {
        total_rate_hz: 29_200.0,
        positive_rate_hz: 13_800.0,
        negative_rate_hz: 15_400.0,
        window_duration_us: 9_800_000,
        total_events: 286_000,
        positive_events: 135_000,
        negative_events: 151_000,
        bucket_duration_us: 10_000,
        buckets: vec![
            capture_protocol::RepresentativeEventWindowBucketDiagnostics {
                start_us: 0,
                total_events: 10,
                positive_events: 5,
                negative_events: 5,
            },
            capture_protocol::RepresentativeEventWindowBucketDiagnostics {
                start_us: 10_000,
                total_events: 10,
                positive_events: 5,
                negative_events: 5,
            },
        ],
    };
    let snapshot = Snapshot {
        phase: Phase::Running,
        source: Some(Source::Camera),
        camera_ready: true,
        diagnostics: Some(diagnostics_fixture(
            capture_protocol::PiezoDiagnostics::default(),
            Some(window),
        )),
        frame: Some(frame(1)),
        ..Snapshot::default()
    };
    let _control = supervisor.install_test_control_channel(snapshot);
    let (_capture, window_cx) = mount(cx, Source::Camera, supervisor, no_discovery());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1_200.), px(900.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));
    let rate = window_cx
        .debug_bounds("event-window-rate")
        .expect("window rate tile");
    let span = window_cx
        .debug_bounds("event-window-span")
        .expect("actual span tile");
    let on = window_cx.debug_bounds("event-window-on").expect("ON tile");
    let off = window_cx
        .debug_bounds("event-window-off")
        .expect("OFF tile");
    let total = window_cx
        .debug_bounds("event-window-total")
        .expect("window total row");
    assert!((f32::from(rate.size.width) - f32::from(span.size.width)).abs() <= 1.0);
    assert!((f32::from(on.size.width) - f32::from(off.size.width)).abs() <= 1.0);
    assert!(f32::from(rate.size.height) > 0.0);
    assert!(f32::from(total.size.width) > f32::from(on.size.width));
    assert!(
        (f32::from(total.origin.y) - (f32::from(on.origin.y) + f32::from(on.size.height))).abs()
            <= 12.0
    );
}

#[test]
fn centre_pane_layout_adds_removes_and_reorders_without_duplicates() {
    let mut layout = CentrePaneLayout::default();
    assert_eq!(
        layout.panes(crate::CentreView::Split).as_slice(),
        &[CentrePaneKind::Events, CentrePaneKind::Contact]
    );
    assert!(layout.add(CentrePaneKind::Needle));
    assert!(!layout.add(CentrePaneKind::Needle));
    assert_eq!(
        layout.split_slice(),
        &[
            CentrePaneKind::Events,
            CentrePaneKind::Contact,
            CentrePaneKind::Needle
        ]
    );
    layout.move_to(CentrePaneKind::Needle, 0);
    assert_eq!(
        layout.split_slice(),
        &[
            CentrePaneKind::Needle,
            CentrePaneKind::Events,
            CentrePaneKind::Contact
        ]
    );
    layout.place_at(CentrePaneKind::Contact, 1);
    assert_eq!(
        layout.split_slice(),
        &[
            CentrePaneKind::Needle,
            CentrePaneKind::Contact,
            CentrePaneKind::Events
        ]
    );
    layout.place_at(CentrePaneKind::Events, 1);
    assert_eq!(
        layout.split_slice(),
        &[
            CentrePaneKind::Needle,
            CentrePaneKind::Events,
            CentrePaneKind::Contact
        ]
    );
    assert_eq!(layout.remove(CentrePaneKind::Events), 2);
    assert_eq!(
        layout.split_slice(),
        &[CentrePaneKind::Needle, CentrePaneKind::Contact]
    );
    assert_eq!(layout.remove(CentrePaneKind::Contact), 1);
    layout.ensure_split_has_two(CentrePaneKind::Needle);
    assert_eq!(
        layout.split_slice(),
        &[CentrePaneKind::Needle, CentrePaneKind::Events]
    );
    assert_eq!(
        layout.panes(crate::CentreView::Needle).as_slice(),
        &[CentrePaneKind::Needle]
    );
}

#[gpui::test]
async fn split_view_adds_needle_reorders_and_removes_views_with_shared_state(
    cx: &mut TestAppContext,
) {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor, no_discovery());
    let handle = window_cx
        .windows()
        .first()
        .copied()
        .expect("shell window");
    window_cx.simulate_window_resize(handle, gpui::size(px(1_200.), px(900.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    let split = window_cx
        .debug_bounds("centre-view-split")
        .expect("split view toggle");
    window_cx.simulate_click(split.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(
        capture.read_with(window_cx, |view, _| view.centre_view),
        super::CentreView::Split
    );
    assert!(window_cx.debug_bounds("centre-pane-view-strip").is_some());
    assert!(window_cx.debug_bounds("centre-pane-slot-events").is_some());
    assert!(window_cx.debug_bounds("centre-pane-slot-contact").is_some());
    assert!(window_cx.debug_bounds("needle-view").is_none());

    capture.update(window_cx, |view, cx| {
        view.piezo_view
            .borrow()
            .needle
            .borrow_mut()
            .toggle_exploded();
        cx.notify();
    });
    let add_needle = window_cx
        .debug_bounds("centre-pane-add-needle")
        .expect("Add Needle control");
    window_cx.simulate_click(add_needle.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(
        capture.read_with(window_cx, |view, _| {
            view.active_centre_panes().as_slice().to_vec()
        }),
        vec![
            super::CentrePaneKind::Events,
            super::CentrePaneKind::Contact,
            super::CentrePaneKind::Needle
        ]
    );
    assert!(window_cx.debug_bounds("needle-view").is_some());
    assert!(
        window_cx.debug_bounds("needle-drive-pane").is_some(),
        "needle exploded state is preserved when the pane joins the split"
    );
    assert!(window_cx.debug_bounds("centre-pane-slot-needle").is_some());
    assert!(window_cx.debug_bounds("centre-pane-add-needle").is_none());
    assert!(
        window_cx
            .debug_bounds("centre-pane-remove-needle")
            .is_some()
    );

    let needle_tab = window_cx
        .debug_bounds("centre-pane-tab-needle")
        .expect("needle pane tab");
    let events_slot = window_cx
        .debug_bounds("centre-pane-slot-events")
        .expect("events pane slot");
    window_cx.simulate_mouse_move(needle_tab.center(), None, gpui::Modifiers::default());
    window_cx.simulate_mouse_down(
        needle_tab.center(),
        gpui::MouseButton::Left,
        gpui::Modifiers::default(),
    );
    window_cx.simulate_mouse_move(
        events_slot.center(),
        Some(gpui::MouseButton::Left),
        gpui::Modifiers::default(),
    );
    window_cx.simulate_mouse_up(
        events_slot.center(),
        gpui::MouseButton::Left,
        gpui::Modifiers::default(),
    );
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(
        capture.read_with(window_cx, |view, _| {
            view.active_centre_panes().as_slice().to_vec()
        }),
        vec![
            super::CentrePaneKind::Needle,
            super::CentrePaneKind::Events,
            super::CentrePaneKind::Contact
        ]
    );
    let needle_slot = window_cx
        .debug_bounds("centre-pane-slot-needle")
        .expect("reordered needle slot");
    let event_slot = window_cx
        .debug_bounds("centre-pane-slot-events")
        .expect("reordered events slot");
    assert!(
        f32::from(needle_slot.origin.y) < f32::from(event_slot.origin.y),
        "reordered needle pane {needle_slot:?} must sit above events pane {event_slot:?}"
    );

    let remove_needle = window_cx
        .debug_bounds("centre-pane-remove-needle")
        .expect("remove needle control");
    window_cx.simulate_click(remove_needle.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert_eq!(
        capture.read_with(window_cx, |view, _| {
            view.active_centre_panes().as_slice().to_vec()
        }),
        vec![
            super::CentrePaneKind::Events,
            super::CentrePaneKind::Contact
        ]
    );
    assert!(window_cx.debug_bounds("needle-view").is_none());

    let add_needle = window_cx
        .debug_bounds("centre-pane-add-needle")
        .expect("Add Needle control after removal");
    window_cx.simulate_click(add_needle.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(
        window_cx.debug_bounds("needle-drive-pane").is_some(),
        "needle state survives re-attaching the pane"
    );
}

#[gpui::test]
async fn needle_scope_channel_setting_updates_preferences(cx: &mut TestAppContext) {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor, no_discovery());
    capture.update(window_cx, |view, cx| {
        view.set_needle_scope_channel(native_instruments::ScopeChannel::Two, cx)
    });
    assert_eq!(
        capture.read_with(window_cx, |view, _| {
            view.preferences
                .lock()
                .expect("lock preferences")
                .needle_scope_channel()
        }),
        native_instruments::ScopeChannel::Two
    );
}
