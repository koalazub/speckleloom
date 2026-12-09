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
        pixels: vec![0; 12],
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

struct SequencedDiscovery {
    results: Mutex<std::collections::VecDeque<Vec<DiscoveredCamera>>>,
}

impl CameraDiscoverySource for SequencedDiscovery {
    fn discover(&self) -> Result<Vec<DiscoveredCamera>, CameraDiscoveryError> {
        Ok(self
            .results
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pop_front()
            .unwrap_or_default())
    }
}

fn sequenced_discovery(results: Vec<Vec<DiscoveredCamera>>) -> CameraDiscovery {
    CameraDiscovery::new(Arc::new(SequencedDiscovery {
        results: Mutex::new(results.into()),
    }))
}

fn press_and_release_keys(window_cx: &mut gpui::VisualTestContext, keys: &'static str) {
    for key in keys.split_whitespace() {
        let keystroke = gpui::Keystroke::parse(key).unwrap();
        window_cx.simulate_event(gpui::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        window_cx.simulate_event(gpui::KeyUpEvent { keystroke });
        window_cx.update(|window, app| window.draw(app).clear(app));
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
            device: "Not checked".into(),
            device_available: false,
            preferences,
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
            source,
            replay_analysis: view_cx.new(crate::replay_analysis_ui::ReplayAnalysisPanel::new),
            telemetry: view_cx.new(|cx| crate::telemetry_ui::TelemetryPanel::new(window, cx)),
            selected_source: source,
            replay_selection_generation: 0,
            command_state: crate::command_state::CommandState::default(),
            frozen_frame: None,
            show_event_view: true,
            preview_focus_mode: false,
            show_telemetry_details: false,
            show_session_details: false,
            show_error_details: false,
            error_details_focus_handle: view_cx.focus_handle(),
            error_retry_focus_handle: view_cx.focus_handle(),
            connection_focus_handle: view_cx.focus_handle(),
            camera_discovery: discovery,
            camera_discovery_task: None,
            camera_usb_event_pending: false,
            calibrated_recording_deadline: None,
            calibrated_recording_deadline_generation: None,
            layout_observations: None,
            layout_state: LayoutState::default(),
            pending_recording_path: None,
            inline_name_edit: Default::default(),
            recording_clock: Default::default(),
            full_screen: false,
            output_path: PathBuf::new(),
            replay_selection: crate::replay_selection::ReplaySelection::Empty,
            replay_completion_handled: false,
            pending_launch: None,
            paint_evidence: Default::default(),
            preview_textures: Default::default(),
            preview_errors: Default::default(),
            preview_view: Default::default(),
            preview_focus_handle: view_cx.focus_handle(),
            _subscriptions: Vec::new(),
        }
    })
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
    let handle = window_cx.windows()[0];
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
    let status = window_cx
        .debug_bounds("recording-status")
        .expect("recording status");
    let calibrate = window_cx
        .debug_bounds("calibrate-toggle")
        .expect("calibrate action");
    assert!(
        status.bottom() <= calibrate.top(),
        "recording status must not share a row with the calibrate action"
    );
}

#[gpui::test]
async fn rail_collapse_controls_live_inside_their_own_rails(cx: &mut TestAppContext) {
    let (capture, window_cx) = mount(cx, Source::Camera, Supervisor::new(), no_discovery());
    let handle = window_cx.windows()[0];
    window_cx.simulate_window_resize(handle, gpui::size(px(1_200.), px(800.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    assert!(window_cx.debug_bounds("left-rail-collapse").is_some());
    assert!(window_cx.debug_bounds("right-rail-collapse").is_some());
    assert!(window_cx.debug_bounds("left-rail-toggle").is_none());
    assert!(window_cx.debug_bounds("right-rail-toggle").is_none());

    let left = window_cx.debug_bounds("left-rail-collapse").unwrap();
    window_cx.simulate_click(left.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    assert!(capture.read_with(window_cx, |view, _| {
        view.layout_state.is_collapsed(RailSide::Left)
    }));
    assert!(window_cx.debug_bounds("left-rail-collapsed").is_some());
    assert!(window_cx.debug_bounds("left-rail-expand").is_some());
    assert!(window_cx.debug_bounds("left-rail-collapse").is_none());

    let expand = window_cx.debug_bounds("left-rail-expand").unwrap();
    window_cx.simulate_click(expand.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    assert!(window_cx.debug_bounds("left-rail-collapse").is_some());
    assert!(window_cx.debug_bounds("left-rail-collapsed").is_none());

    let right = window_cx.debug_bounds("right-rail-collapse").unwrap();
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
        "could not open a supported event camera; fixture detail {}",
        "USB lookup".repeat(80)
    );
    let diagnostic =
        super::session_diagnostics::SessionDiagnostic::from_worker("camera_unavailable", &detail);
    let _control = supervisor.install_test_control_channel(Snapshot {
        phase: Phase::Error,
        source: Some(Source::Camera),
        message: "No camera connected".into(),
        session_errors: vec![diagnostic],
        ..Snapshot::default()
    });
    let snapshot = supervisor.snapshot();
    assert!(
        snapshot.session_errors[0]
            .title()
            .contains("No camera connected")
    );
    assert_eq!(snapshot.session_errors[0].category, "camera_unavailable");
    assert!(
        snapshot.session_errors[0].detail.len()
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
    assert!(supervisor.snapshot().session_errors[0].can_retry_camera());
    assert_eq!(supervisor.snapshot().source, Some(Source::Camera));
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
    assert!(matches!(
        state,
        CameraDiscoveryState::Detected(ref cameras) if cameras.len() == 1
    ));
    assert!(state.hardware_label().contains("Workshop Camera"));
    assert!(!state.hardware_label().contains("disconnected"));
    assert!(state.hardware_detail().contains("SN-42"));
    assert!(status.contains("Camera detected"));
    assert_eq!(prompt.unwrap().label(), "Camera detected");
    let preview = ui_design::CameraConnectionState::from_snapshot(&supervisor.snapshot());
    assert!(!preview.label().contains("disconnected"));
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
    assert!(matches!(
        state,
        CameraDiscoveryState::Detected(ref cameras) if cameras.len() == 2
    ));
    assert_eq!(
        state.hardware_state(),
        ui_design::CameraHardwareState::Detected
    );
    assert!(state.hardware_label().contains("2 supported cameras"));
    assert!(status.contains("Disconnect all but one"));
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
