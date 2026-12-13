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
            centre_view: super::CentreView::Events,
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
            replay_completion_handled: false,
            pending_launch: None,
            paint_evidence: Default::default(),
            preview_textures: Default::default(),
            preview_errors: Default::default(),
            preview_view: Default::default(),
            preview_focus_handle: view_cx.focus_handle(),
            piezo_focus_handle: view_cx.focus_handle(),
            piezo_view: std::rc::Rc::new(std::cell::RefCell::new(PiezoViewState::default())),
            agent_bridge: None,
            bridge_command_queue: agent_bridge::BridgeCommandQueue::new(),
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
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Ok(changed) = preferences.changed(crate::settings::SettingsChanges {
            output_dir: Some(output_dir.clone()),
            ..Default::default()
        }) {
            *preferences = changed;
        }
        let snapshot = view.supervisor.snapshot();
        view.command_state.reconcile(&snapshot);
        cx.notify();
    });
    let handle = window_cx.windows()[0];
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
    let handle = window_cx.windows()[0];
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
            .unwrap_or_else(|| panic!("rendered shell region {selector} at minimum size"));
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
    let handle = window_cx.windows()[0];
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
    let handle = window_cx.windows()[0];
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

#[gpui::test]
async fn mounted_left_rail_drag_continues_outside_the_handle(cx: &mut TestAppContext) {
    let (capture, window_cx) = mount(cx, Source::Camera, Supervisor::new(), no_discovery());
    let handle_window = window_cx.windows()[0];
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
    let handle_window = window_cx.windows()[0];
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
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Ok(changed) = preferences.changed(crate::settings::SettingsChanges {
            developer_mode: Some(true),
            ..Default::default()
        }) {
            *preferences = changed;
        }
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(window_cx.debug_bounds("telemetry-section").is_some());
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
    let bounds = view.bounds.unwrap();
    let base = view.base_rect(bounds).unwrap();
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
    assert!(Arc::ptr_eq(view.frozen_frame.as_ref().unwrap(), &candidate));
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
    let (zoom, pan) = (view.zoom, view.pan);
    assert!(view.cancel_draft_or_clear_selection());
    assert_eq!(view.selection.committed(), None);
    assert!(view.frozen_frame.is_none());
    assert_eq!(view.pointer, PreviewPointerState::Idle);
    assert!((view.zoom - zoom).abs() < 0.01);
    assert!((view.pan.0 - pan.0).abs() < 0.01);
    assert!((view.pan.1 - pan.1).abs() < 0.01);
    assert!(!view.cancel_draft_or_clear_selection());

    assert_eq!(
        preview_magnify_commit(&mut view, true, frame(10)),
        PreviewPointerRelease::MagnifyCommitted
    );
    view.reset();
    assert_eq!(view.zoom, 1.0);
    assert_eq!(view.pan, (0.0, 0.0));
    assert_eq!(view.pointer, PreviewPointerState::Idle);
    assert_eq!(view.selection.committed(), None);
    assert_eq!(view.selection.draft(), None);
    assert!(view.frozen_frame.is_none());
}
