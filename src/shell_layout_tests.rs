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
            replay_completion_handled: false,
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
        "could not open a supported event camera. Fixture detail {}",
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

#[gpui::test]
async fn recording_pane_tops_right_rail_and_bench_toggle_flips_preferences(
    cx: &mut TestAppContext,
) {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor.clone(), no_discovery());
    let handle = window_cx.windows()[0];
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
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .darken_bench_displays()
    }));
    assert!(!supervisor.bench_displays_required());

    window_cx.simulate_click(bench_toggle.center(), gpui::Modifiers::default());
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(capture.read_with(window_cx, |view, _| {
        view.preferences
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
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
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .darken_bench_displays()
    }));
    assert!(!supervisor.bench_displays_required());
}

#[gpui::test]
async fn recording_bench_row_label_fits_inside_the_recording_pane_at_rail_width(
    cx: &mut TestAppContext,
) {
    let (_capture, window_cx) = mount(cx, Source::Camera, Supervisor::new(), no_discovery());
    let handle = window_cx.windows()[0];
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
    assert!(
        label_right <= f32::from(bench_toggle.origin.x) + 1.0,
        "bench row label {bench_label:?} must end before bench toggle {bench_toggle:?}"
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
    let handle = window_cx.windows()[0];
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
    let handle = window_cx.windows()[0];
    window_cx.simulate_window_resize(handle, gpui::size(px(1200.), px(900.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    assert!(window_cx.debug_bounds("command-palette").is_none());
    assert!(!capture.read_with(window_cx, |view, _| view.palette_bench_darkening()));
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
            let palette_entries = view.palette_entries_for(state);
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
    assert!(capture.read_with(window_cx, |view, _| view.palette_bench_darkening()));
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
    let handle = window_cx.windows()[0];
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
            .unwrap_or_else(|| panic!("expected debug bounds for {selector}"));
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
    assert!(!capture.read_with(window_cx, |view, _| view.palette_auto_setup_bench()));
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
            .unwrap_or_else(|poisoned| poisoned.into_inner());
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
async fn command_palette_auto_setup_bench_toggles_master_setting(cx: &mut TestAppContext) {
    cx.update(|app| app.bind_keys(crate::app_menu::key_bindings()));
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor.clone(), no_discovery());
    let handle = window_cx.windows()[0];
    window_cx.simulate_window_resize(handle, gpui::size(px(1200.), px(900.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    window_cx.run_until_parked();
    window_cx.update(|window, app| window.draw(app).clear(app));

    assert!(!capture.read_with(window_cx, |view, _| view.palette_auto_setup_bench()));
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
            let entries = view.palette_entries_for(state);
            state.selected_entry(&entries).map(|entry| entry.action)
        })
    });
    assert_eq!(
        selected_action,
        Some(crate::command_palette::PaletteAction::ToggleAutoSetupBench)
    );

    press_and_release_keys(window_cx, "enter");
    window_cx.update(|window, app| window.draw(app).clear(app));
    assert!(capture.read_with(window_cx, |view, _| view.palette_auto_setup_bench()));
    assert_eq!(
        supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::Both
    );
}

#[gpui::test]
async fn recording_rejection_renders_prominent_diagnostics_and_recording_alerts(
    cx: &mut TestAppContext,
) {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor.clone(), no_discovery());
    let handle = window_cx.windows()[0];
    window_cx.simulate_window_resize(handle, gpui::size(px(1200.), px(1800.)));
    window_cx.update(|window, app| window.draw(app).clear(app));
    capture.update(window_cx, |view, cx| {
        view.command_state
            .reject_recording("Recording is blocked until the bench displays are darkened.");
        cx.notify();
    });
    window_cx.update(|window, app| window.draw(app).clear(app));

    assert!(
        window_cx.debug_bounds("diagnostics-alert").is_some(),
        "Diagnostics must show a prominent alert for a recording rejection"
    );
    assert!(
        window_cx
            .debug_bounds("diagnostics-command-alert")
            .is_some(),
        "command rejection must use the shared alert primitive"
    );
    assert!(
        window_cx.debug_bounds("recording-warning-alert").is_some(),
        "Recording pane must show a visible warning indicator"
    );
}

#[gpui::test]
async fn recheck_usb_button_retries_bench_instruments_without_sticky_status(
    cx: &mut TestAppContext,
) {
    let supervisor = Supervisor::new();
    supervisor.suppress_bench_spawn_for_test();
    let (capture, window_cx) = mount(cx, Source::Camera, supervisor.clone(), no_discovery());
    capture.update(window_cx, |view, _| {
        let mut preferences = view
            .preferences
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *preferences = preferences
            .changed(settings::SettingsChanges {
                auto_setup_bench: Some(true),
                auto_setup_wavegen: Some(true),
                auto_setup_scope: Some(true),
                ..Default::default()
            })
            .expect("enable bench auto setup");
        view.sync_bench_setup();
        view.status = "Bench fixture".into();
    });
    assert_eq!(
        supervisor.bench_setup_targets(),
        native_instruments::BenchInstrumentTargets::Both
    );
    let handle = window_cx.windows()[0];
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
