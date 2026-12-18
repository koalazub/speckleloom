use crate::*;
use std::cell::RefCell;
use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::task::Poll;

const MAX_CACHED_BENCH_STATES: usize = 4;
const PENDING_BENCH_APPLY_TIMEOUT: Duration = Duration::from_secs(5);

struct CachedBenchState {
    source: process_supervisor::SnapshotSource,
    bench: Arc<native_instruments::BenchInstrumentsUpdate>,
}

thread_local! {
    static BENCH_STATE_CACHE: RefCell<Vec<CachedBenchState>> =
        const { RefCell::new(Vec::new()) };
}

pub(crate) fn cached_bench_state(
    supervisor: &Supervisor,
) -> Arc<native_instruments::BenchInstrumentsUpdate> {
    BENCH_STATE_CACHE
        .with(|cache| {
            cache
                .borrow()
                .iter()
                .find(|entry| entry.source.is_live() && entry.source.matches(supervisor))
                .map(|entry| Arc::clone(&entry.bench))
        })
        .unwrap_or_else(|| Arc::new(supervisor.bench_state_snapshot()))
}

fn store_cached_bench_state(
    supervisor: &Supervisor,
    bench: native_instruments::BenchInstrumentsUpdate,
) -> bool {
    let source = supervisor.snapshot_source();
    BENCH_STATE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.retain(|entry| entry.source.is_live());
        if let Some(entry) = cache
            .iter_mut()
            .find(|entry| entry.source.matches(supervisor))
        {
            if entry.bench.as_ref() == &bench {
                return false;
            }
            entry.bench = Arc::new(bench);
            return true;
        }
        if cache.len() >= MAX_CACHED_BENCH_STATES {
            cache.remove(0);
        }
        cache.push(CachedBenchState {
            source,
            bench: Arc::new(bench),
        });
        true
    })
}

#[derive(Clone, Debug, PartialEq)]
struct NeedleRequestTrigger {
    active: bool,
    selected_channel: native_instruments::ScopeChannel,
    wavegen_setup: native_instruments::InstrumentSetupState,
    scope_setup: native_instruments::InstrumentSetupState,
    wavegen_display: native_instruments::InstrumentDisplayState,
    scope_display: native_instruments::InstrumentDisplayState,
    setup_generation: u64,
    display_generation: u64,
    applied_targets: native_instruments::BenchInstrumentTargets,
    applied_preset_present: bool,
    wavegen_snapshot_present: bool,
    scope_snapshot_present: bool,
}

impl NeedleRequestTrigger {
    fn from_update(
        bench: &native_instruments::BenchInstrumentsUpdate,
        active: bool,
        selected_channel: native_instruments::ScopeChannel,
    ) -> Self {
        Self {
            active,
            selected_channel,
            wavegen_setup: bench.wavegen_setup.clone(),
            scope_setup: bench.scope_setup.clone(),
            wavegen_display: bench.wavegen_display.clone(),
            scope_display: bench.scope_display.clone(),
            setup_generation: bench.setup_generation,
            display_generation: bench.display_generation,
            applied_targets: bench.applied_targets,
            applied_preset_present: bench.applied_preset.is_some(),
            wavegen_snapshot_present: bench.wavegen_snapshot.is_some(),
            scope_snapshot_present: bench.scope_snapshot.is_some(),
        }
    }
}

#[derive(Default)]
struct NeedleMeasurementPump {
    last_trigger: Option<NeedleRequestTrigger>,
    pending_trigger: bool,
}

struct BridgePumpState {
    needle: NeedleMeasurementPump,
    last_voice_status: Option<voice_commands::VoiceListenerStatus>,
    last_harvest_paint: Option<(u64, u64, u64)>,
    last_harvest_discovery: Option<camera_discovery::CameraDiscoveryState>,
    last_bridge_fault: Option<agent_bridge::BridgeWorkerFault>,
}

fn classify_camera_connect_failure(
    snapshot: &Snapshot,
) -> camera_discovery::AutoConnectFailureClass {
    use session_diagnostics::DiagnosticKind;
    match session_diagnostics::SessionDiagnostic::primary(&snapshot.session_errors)
        .map(|diagnostic| diagnostic.kind)
    {
        Some(DiagnosticKind::CameraUnsupported | DiagnosticKind::CameraUnavailable) => {
            camera_discovery::AutoConnectFailureClass::Permanent
        }
        _ => camera_discovery::AutoConnectFailureClass::Transient,
    }
}

fn pump_needle_measurement<R>(
    needle: &mut needle_view::NeedleViewState,
    bench: &native_instruments::BenchInstrumentsUpdate,
    calibration: Option<&needle_model::NeedleCalibration>,
    active: bool,
    channel: native_instruments::ScopeChannel,
    state: &mut NeedleMeasurementPump,
    mut request: R,
) -> bool
where
    R: FnMut(native_instruments::ScopeChannel) -> Result<(), needle_model::LvdtRequestError>,
{
    needle.adopt_selected_channel(channel);
    needle.observe_bench(bench, calibration, active);
    let trigger = NeedleRequestTrigger::from_update(bench, active, channel);
    if state.last_trigger.as_ref() != Some(&trigger) {
        state.last_trigger = Some(trigger);
        state.pending_trigger = true;
    }
    if !state.pending_trigger {
        return false;
    }
    if !active {
        state.pending_trigger = false;
        return false;
    }
    let signature = needle_model::BenchRequestSignature::from_update(bench);
    if !needle.should_request_lvdt(bench.updated_unix_ms, &signature) {
        return false;
    }
    let result = request(channel);
    needle.record_lvdt_request(bench.updated_unix_ms, signature, result);
    state.pending_trigger = false;
    true
}

fn pump_bridge_tick(
    this: &mut CaptureWindow,
    state: &mut BridgePumpState,
    cx: &mut Context<'_, CaptureWindow>,
) -> Option<Instant> {
    let mut changed = false;
    while let Some(queued) = this.bridge_command_queue.take_next() {
        let (accepted, message) = this.execute_bridge_command(queued.command, cx);
        if !accepted {
            this.status = message.clone();
            changed = true;
        }
        queued.complete(accepted, message);
    }
    match this.sync_voice_listener(VoiceListenerTrigger::Reconcile) {
        Ok(true) => changed = true,
        Ok(false) => {}
        Err(error) => {
            this.status = error.to_string();
            changed = true;
        }
    }
    match try_lock_voice_listener_status(&this.voice_listener_status).map(|status| status.clone()) {
        Ok(voice_status) => {
            if state.last_voice_status.as_ref() != Some(&voice_status) {
                state.last_voice_status = Some(voice_status);
                changed = true;
            }
        }
        Err(error) => {
            let message = error.to_string();
            if this.status != message {
                this.status = message;
                changed = true;
            }
        }
    }
    let bridge_fault = this
        .agent_bridge
        .as_ref()
        .and_then(agent_bridge::AgentBridge::worker_fault);
    if state.last_bridge_fault != bridge_fault {
        if let Some(fault) = bridge_fault.as_ref() {
            this.status = format!("Agent bridge worker failed: {fault}");
        }
        state.last_bridge_fault = bridge_fault;
        changed = true;
    }
    let bench_state = this.supervisor.pump_bench_state();
    if store_cached_bench_state(&this.supervisor, bench_state.clone()) {
        changed = true;
    }
    if this.expire_pending_bench_apply(bench_state.updated_unix_ms) {
        changed = true;
    }
    let preferences = match with_preferences(&this.preferences, |preferences| {
        (
            preferences.needle_calibration().cloned(),
            preferences.needle_scope_channel(),
            preferences.needle_soft_limits(),
        )
    }) {
        Ok(preferences) => Some(preferences),
        Err(error) => {
            let message = error.to_string();
            if this.status != message {
                this.status = message;
                changed = true;
            }
            None
        }
    };
    if let Some((calibration, channel, limits)) = preferences {
        let needle_active =
            this.show_event_view && this.active_centre_panes().contains(CentrePaneKind::Needle);
        let needle_state = this.piezo_view.borrow().needle.clone();
        let request_changed = {
            let supervisor = &this.supervisor;
            let mut needle = needle_state.borrow_mut();
            needle.set_soft_limits(limits);
            pump_needle_measurement(
                &mut needle,
                &bench_state,
                calibration.as_ref(),
                needle_active,
                channel,
                &mut state.needle,
                |channel| {
                    supervisor
                        .request_lvdt_measurement(channel)
                        .map_err(needle_model::LvdtRequestError::rejected)
                },
            )
        };
        if request_changed {
            changed = true;
        }
        if needle_view::NeedleViewState::prepare_ui(&needle_state, cx) {
            changed = true;
        }
    }
    if this.agent_bridge.is_some() {
        let paint = this.paint_evidence.get();
        let discovery = this.camera_discovery.state().clone();
        if state.last_harvest_paint != Some(paint)
            || state.last_harvest_discovery.as_ref() != Some(&discovery)
        {
            state.last_harvest_paint = Some(paint);
            state.last_harvest_discovery = Some(discovery);
            this.harvest_agent_bridge();
        }
    } else {
        state.last_harvest_paint = None;
        state.last_harvest_discovery = None;
    }
    if changed {
        cx.notify();
    }
    this.pending_bench_apply
        .map(|(_, _, started)| started + PENDING_BENCH_APPLY_TIMEOUT)
}

impl CaptureWindow {
    pub(crate) fn choose_recording_provenance(&mut self, cx: &mut Context<'_, Self>) {
        if self.reject_during_close(cx) {
            return;
        }
        self.provenance.cancel();
        let generation = self.provenance.generation;
        let selected = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Inspect recording file".into()),
        });
        self.status = "Choose a recording to inspect…".into();
        cx.spawn(async move |this, cx| {
            let selection = selected.await;
            if let Err(error) = this.update(cx, |this, cx| {
                if this.provenance.generation != generation
                    || this.close_state.borrow().blocks_actions()
                {
                    return;
                }
                match selection {
                    Ok(Ok(Some(paths))) => match paths.as_slice() {
                        [path] => this.inspect_recording_provenance(path.clone(), cx),
                        _ => this.status = "Choose one recording to inspect.".into(),
                    },
                    Ok(Ok(None)) => this.status = "No recording inspected.".into(),
                    Ok(Err(error)) => {
                        this.status = format!("Couldn't open the file picker: {error}. Try again.");
                    }
                    Err(error) => {
                        this.status = format!("The file picker closed: {error}. Try again.");
                    }
                }
                cx.notify();
            }) {
                report_detached_ui_update("recording provenance picker update", error);
            }
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn inspect_recording_provenance(
        &mut self,
        path: PathBuf,
        cx: &mut Context<'_, Self>,
    ) {
        if self.reject_during_close(cx) {
            return;
        }
        self.provenance.cancel();
        let generation = self.provenance.generation;
        let cancellation = recording_provenance::InspectionCancellation::default();
        let token = cancellation.token();
        self.status = format!("Reading recording details from {}…", path.display());
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { recording_provenance::load(&path, &token) })
                .await;
            let open_task = match this.update(cx, |this, cx| {
                if this.provenance.generation != generation
                    || this.close_state.borrow().blocks_actions()
                {
                    return None;
                }
                match result {
                    Ok(provenance) => {
                        Some(recording_context_ui::open_inspector_task(provenance, cx))
                    }
                    Err(error) => {
                        this.provenance.finish_inspection();
                        this.status = format!(
                            "Couldn't read that recording: {error}. Choose another MCAP file."
                        );
                        cx.notify();
                        None
                    }
                }
            }) {
                Ok(open_task) => open_task,
                Err(error) => {
                    report_detached_ui_update("recording provenance inspection update", error);
                    return;
                }
            };
            let Some(open_task) = open_task else {
                return;
            };
            let weak = this.clone();
            cx.spawn(async move |cx| {
                let opened = open_task.await;
                let handled = weak.update(cx, |this, cx| {
                    if this.provenance.generation != generation
                        || this.close_state.borrow().blocks_actions()
                    {
                        if let Ok(handle) = &opened {
                            if let Err(error) =
                                handle.update(cx, |_, window, _| window.remove_window())
                            {
                                report_detached_ui_update("stale provenance window removal", error);
                            }
                        }
                        return;
                    }
                    this.provenance.finish_inspection();
                    match &opened {
                        Ok(handle) => {
                            if let Some(previous) = this.provenance.open(*handle) {
                                if let Err(error) =
                                    previous.update(cx, |_, window, _| window.remove_window())
                                {
                                    report_detached_ui_update(
                                        "replaced provenance window removal",
                                        error,
                                    );
                                }
                            }
                            this.status = "Recording details loaded.".into();
                        }
                        Err(error) => {
                            this.status =
                                format!("Couldn't open the recording details: {error}. Try again.");
                        }
                    }
                    cx.notify();
                });
                if let Err(error) = handled {
                    report_detached_ui_update("provenance inspection UI update", error);
                    if let Ok(handle) = opened
                        && let Err(error) = handle.update(cx, |_, window, _| window.remove_window())
                    {
                        report_detached_ui_update("orphaned provenance window removal", error);
                    }
                }
            })
            .detach();
        });
        self.provenance.begin_inspection(task, cancellation);
        cx.notify();
    }

    pub(crate) fn cancel_provenance_inspection(&mut self, cx: &mut Context<'_, Self>) {
        self.provenance.cancel();
        self.status = "Inspection cancelled.".into();
        cx.notify();
    }

    pub(crate) fn open_recording_context(&mut self, cx: &mut Context<'_, Self>) {
        if self.reject_during_close(cx) {
            return;
        }
        if let Some(handle) = self.recording_context_handle.live_handle(cx) {
            if let Err(error) = handle.update(cx, |_, window, _| window.activate_window()) {
                report_detached_ui_update("recording context activation", error);
            }
            return;
        }
        let Some(ticket) = self.recording_context_handle.begin_opening() else {
            return;
        };
        let supervisor = self.supervisor.clone();
        cx.spawn(async move |this, cx| {
            let open_task = match this.update(cx, |this, cx| {
                (!this.close_state.borrow().blocks_actions()
                    && this.recording_context_handle.is_ticket_active(ticket))
                .then(|| recording_context_ui::open_editor_task(supervisor, cx))
            }) {
                Ok(open_task) => open_task,
                Err(error) => {
                    report_detached_ui_update("recording context opening check", error);
                    return;
                }
            };
            let Some(open_task) = open_task else {
                if let Err(error) = this.update(cx, |this, _| {
                    this.recording_context_handle.fail_opening(ticket);
                }) {
                    report_detached_ui_update("recording context ticket cleanup", error);
                }
                return;
            };
            let result = open_task.await;
            let handled = this.update(cx, |this, cx| {
                match &result {
                    Ok(handle) => {
                        if this.close_state.borrow().blocks_actions()
                            || !this
                                .recording_context_handle
                                .finish_opening(ticket, *handle)
                        {
                            this.recording_context_handle.fail_opening(ticket);
                            if let Err(error) =
                                handle.update(cx, |_, window, _| window.remove_window())
                            {
                                report_detached_ui_update(
                                    "stale recording context window removal",
                                    error,
                                );
                            }
                        }
                    }
                    Err(error) => {
                        if this.recording_context_handle.fail_opening(ticket) {
                            this.status =
                                format!("Couldn't open recording context: {error}. Try again.");
                        }
                    }
                }
                cx.notify();
            });
            if let Err(error) = handled {
                report_detached_ui_update("recording context UI update", error);
                if let Ok(handle) = result
                    && let Err(error) = handle.update(cx, |_, window, _| window.remove_window())
                {
                    report_detached_ui_update("orphaned recording context window removal", error);
                }
            }
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        if supervisor_is_active(&self.supervisor) {
            return;
        }
        let camera_ready = self.applied_snapshot().camera_ready;
        self.status = if camera_ready {
            "Camera was connected before. Start the camera preview to use it again.".into()
        } else {
            "Check the camera's USB connection, then start the camera preview.".into()
        };
        cx.notify();
    }

    pub(crate) fn camera_activity(&self) -> camera_discovery::CameraAvailability {
        let snapshot = self.supervisor.snapshot();
        self.camera_activity_from_snapshot(&snapshot)
    }

    pub(crate) fn camera_activity_from_snapshot(
        &self,
        snapshot: &Snapshot,
    ) -> camera_discovery::CameraAvailability {
        let session_active = snapshot.phase.is_active();
        let recording_active = self.command_state.recording_active() == Some(true);
        let replay_active = session_active
            && (self.source_mode.session_source() == Source::Replay
                || snapshot.source == Some(Source::Replay));
        camera_discovery::CameraAvailability::resolve(
            self.close_state.borrow().blocks_actions(),
            recording_active,
            replay_active,
            session_active,
            self.replay_selection.is_loaded(),
        )
    }

    pub(crate) fn camera_worker_active(&self) -> bool {
        let snapshot = self.supervisor.snapshot_shared();
        snapshot.phase.is_active() && snapshot.source == Some(Source::Camera)
    }

    pub(crate) fn wake_event_loop(&self) {
        self.bridge_command_queue.notify();
    }

    pub(crate) fn start_camera_discovery(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(Err(error)) =
            self.reconcile_hardware_connections(HardwareReconcileTrigger::Startup, cx)
        {
            self.status = error.to_string();
            cx.notify();
        }
        self.wake_event_loop();
    }

    pub(crate) fn request_camera_discovery(
        &mut self,
        origin: CameraDiscoveryOrigin,
        cx: &mut Context<'_, Self>,
    ) {
        if self.close_state.borrow().blocks_actions() {
            return;
        }
        if let Some((generation, origin)) = self.camera_discovery.begin_probe(origin) {
            self.spawn_camera_discovery_task(generation, origin, cx);
        }
        self.wake_event_loop();
        cx.notify();
    }

    fn spawn_camera_discovery_task(
        &mut self,
        generation: u64,
        origin: CameraDiscoveryOrigin,
        cx: &mut Context<'_, Self>,
    ) {
        let source = self.camera_discovery.source();
        self.camera_discovery_task = Some(cx.spawn(async move |this, cx| {
            let mut generation = generation;
            let mut origin = origin;
            loop {
                let discovery_source = std::sync::Arc::clone(&source);
                let result = cx
                    .background_executor()
                    .spawn(async move { discovery_source.discover() })
                    .await;
                let next = this.update(cx, |this, cx| {
                    this.finish_camera_discovery(generation, origin, result, cx);
                    this.camera_discovery.next_probe_after_finish()
                });
                match next {
                    Ok(Some((next_generation, next_origin))) => {
                        generation = next_generation;
                        origin = next_origin;
                    }
                    _ => break,
                }
            }
        }));
    }

    pub(crate) fn finish_camera_discovery(
        &mut self,
        generation: u64,
        origin: CameraDiscoveryOrigin,
        result: Result<Vec<native_camera::DiscoveredCamera>, native_camera::CameraDiscoveryError>,
        cx: &mut Context<'_, Self>,
    ) {
        if self.close_state.borrow().blocks_actions()
            || !self.camera_discovery.finish(generation, result)
        {
            return;
        }
        match origin {
            CameraDiscoveryOrigin::Manual => self.finish_manual_camera_connect(cx),
            CameraDiscoveryOrigin::Startup | CameraDiscoveryOrigin::UsbEvent => {
                self.reconcile_camera_auto_connect(cx)
            }
        }
        self.wake_event_loop();
        cx.notify();
    }

    pub(crate) fn finish_manual_camera_connect(&mut self, cx: &mut Context<'_, Self>) {
        let decision = camera_discovery::manual_connect_decision(
            self.camera_discovery.state(),
            self.camera_activity(),
        );
        match decision {
            camera_discovery::ManualConnectDecision::Connect(camera) => {
                self.source_mode.select(Source::Camera);
                self.start_camera(cx);
                self.status = format!(
                    "{} detected. Starting the camera preview…",
                    camera.display_name
                );
            }
            decision => {
                if let Some(message) = decision.status_message() {
                    self.status = message;
                }
            }
        }
    }

    pub(crate) fn reconcile_camera_auto_connect(&mut self, cx: &mut Context<'_, Self>) {
        let snapshot = self.supervisor.snapshot();
        self.reconcile_camera_auto_connect_with_snapshot(&snapshot, cx);
    }

    pub(crate) fn reconcile_camera_auto_connect_with_snapshot(
        &mut self,
        snapshot: &Snapshot,
        cx: &mut Context<'_, Self>,
    ) {
        if self.close_state.borrow().blocks_actions() {
            return;
        }
        let now = Instant::now();
        if snapshot
            .source
            .is_some_and(|source| source != Source::Camera)
        {
            self.camera_discovery.reset_auto_connect_attempt();
        }
        if let Some(generation) = self
            .camera_discovery
            .auto_connect_failure_tracking_generation()
        {
            if snapshot.source == Some(Source::Camera) && snapshot.phase == Phase::Running {
                self.camera_discovery
                    .record_auto_connect_connected(generation);
            } else if snapshot.phase == Phase::Error
                && matches!(snapshot.source, Some(Source::Camera) | None)
            {
                let failure_class = classify_camera_connect_failure(snapshot);
                self.camera_discovery
                    .record_auto_connect_failure(generation, failure_class, now);
            } else if let Some(connecting) =
                self.camera_discovery.connecting_auto_connect_generation()
                && snapshot.source == Some(Source::Camera)
                && matches!(snapshot.phase, Phase::Idle | Phase::Completed)
            {
                self.camera_discovery.record_auto_connect_failure(
                    connecting,
                    camera_discovery::AutoConnectFailureClass::Transient,
                    now,
                );
            }
        }
        if self
            .camera_discovery
            .auto_connect_failure_tracking_generation()
            .is_none()
            && snapshot.source == Some(Source::Camera)
            && snapshot.phase == Phase::Running
        {
            let supported = self.camera_discovery.state().supported_cameras();
            if let [camera] = supported.as_slice() {
                self.camera_discovery
                    .mark_active_identity(camera.identity());
            }
        }
        let allow_auto_connect = match self.hardware_requirements() {
            Ok(requirements) => requirements.auto_connect_camera,
            Err(error) => {
                self.status = error.to_string();
                cx.notify();
                return;
            }
        };
        if !allow_auto_connect {
            self.camera_discovery.reset_auto_connect_attempt();
            return;
        }
        match self
            .camera_discovery
            .update_auto_connect_at(self.camera_activity_from_snapshot(snapshot), now)
        {
            camera_discovery::AutoConnectDecision::Connect(camera) => {
                let generation = self.camera_discovery.connecting_auto_connect_generation();
                self.source_mode.select(Source::Camera);
                self.launch_camera(cx);
                if supervisor_is_active(&self.supervisor) {
                    self.status = format!(
                        "{} detected. Starting the camera preview…",
                        camera.display_name
                    );
                } else if let Some(generation) = generation {
                    self.camera_discovery.record_auto_connect_failure(
                        generation,
                        camera_discovery::AutoConnectFailureClass::Transient,
                        Instant::now(),
                    );
                }
            }
            camera_discovery::AutoConnectDecision::Prompt(notice) => {
                self.status = format!("{}: {}", notice.label(), notice.description());
            }
            camera_discovery::AutoConnectDecision::Multiple { supported_count } => {
                self.status = format!(
                    "{supported_count} supported cameras are connected. Disconnect all but one, then choose Connect Camera."
                );
            }
            camera_discovery::AutoConnectDecision::Idle => {}
        }
        self.schedule_camera_auto_connect_retry(cx);
    }

    fn schedule_camera_auto_connect_retry(&mut self, cx: &mut Context<'_, Self>) {
        let Some((token, deadline)) = self.camera_discovery.auto_connect_retry_wake() else {
            return;
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(remaining).await;
            if let Err(error) = this.update(cx, |this, cx| {
                if this.camera_discovery.clear_auto_connect_retry_wake(token) {
                    this.reconcile_camera_auto_connect(cx);
                }
            }) {
                report_detached_ui_update("camera auto-connect retry update", error);
            }
        })
        .detach();
    }

    pub(crate) fn connect_camera(&mut self, cx: &mut Context<'_, Self>) {
        if self.reject_during_close(cx) {
            return;
        }
        self.camera_discovery.reset_auto_connect_attempt();
        if self.command_state.recording_active() == Some(true) {
            self.status = "Stop Recording before connecting a camera.".into();
            cx.notify();
            return;
        }
        if supervisor_is_active(&self.supervisor) {
            self.pending_launch = Some(PendingLaunch::ConnectCamera);
            self.supervisor.stop();
            self.status = "Stopping the active session to connect the camera…".into();
            cx.notify();
            return;
        }
        self.status = "Checking for camera…".into();
        self.request_camera_discovery(CameraDiscoveryOrigin::Manual, cx);
    }

    pub(crate) fn handle_usb_event(
        &mut self,
        event: native_usb::UsbEvent,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            native_usb::UsbEvent::Attached | native_usb::UsbEvent::Detached => {
                self.camera_discovery
                    .reset_auto_connect_for_topology_change(Instant::now());
                self.camera_usb_reconcile_generation =
                    self.camera_usb_reconcile_generation.wrapping_add(1);
                let generation = self.camera_usb_reconcile_generation;
                self.camera_usb_reconcile_pending = true;
                self.wake_event_loop();
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(USB_TOPOLOGY_COALESCE_DELAY)
                        .await;
                    if let Err(error) = this.update(cx, |this, cx| {
                        if !this.camera_usb_reconcile_pending
                            || this.camera_usb_reconcile_generation != generation
                        {
                            return;
                        }
                        this.camera_usb_reconcile_pending = false;
                        if let Some(Err(reconcile_error)) = this.reconcile_hardware_connections(
                            HardwareReconcileTrigger::UsbTopologyChanged,
                            cx,
                        ) {
                            this.status = reconcile_error.to_string();
                        }
                        this.wake_event_loop();
                    }) {
                        report_detached_ui_update("USB topology reconciliation update", error);
                    }
                })
                .detach();
            }
        }
    }

    pub(crate) fn hardware_requirements(
        &self,
    ) -> Result<hardware_requirements::HardwareRequirements, UiStateLockError> {
        with_preferences(&self.preferences, |preferences| {
            preferences.hardware_requirements()
        })
    }

    pub(crate) fn effective_bench_requirements(&self) -> hardware_requirements::BenchRequirements {
        self.supervisor.bench_requirements()
    }

    pub(crate) fn effective_bench_targets(&self) -> native_instruments::BenchInstrumentTargets {
        self.effective_bench_requirements().targets
    }

    pub(crate) fn dismiss_notification(
        &mut self,
        kind: NotificationKind,
        cx: &mut Context<'_, Self>,
    ) {
        self.dismissed_notifications.dismiss(kind);
        cx.notify();
    }

    pub(crate) fn recheck_bench_usb(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(Err(error)) =
            self.reconcile_hardware_connections(HardwareReconcileTrigger::BenchRecheck, cx)
        {
            self.status = error.to_string();
            cx.notify();
        }
        self.wake_event_loop();
    }

    pub(crate) fn apply_bench_instrument(
        &mut self,
        target: native_instruments::BenchInstrumentTargets,
        cx: &mut Context<'_, Self>,
    ) {
        if self.close_state.borrow().blocks_actions() {
            return;
        }
        if self.command_state.recording_active() == Some(true)
            || self.supervisor.is_recording_preparation_active()
            || self.supervisor.calibrated_recording().is_active()
        {
            self.status = "Stop recording and calibration before changing bench settings.".into();
            cx.notify();
            return;
        }
        let preset = match with_preferences(&self.preferences, settings::Settings::bench_preset) {
            Ok(preset) => preset,
            Err(error) => {
                self.status = error.to_string();
                cx.notify();
                return;
            }
        };
        let current = self.supervisor.bench_requirements().targets;
        let targets = match target {
            native_instruments::BenchInstrumentTargets::None => return,
            native_instruments::BenchInstrumentTargets::WavegenOnly => {
                native_instruments::BenchInstrumentTargets::from_sections(
                    true,
                    current.includes_scope(),
                )
            }
            native_instruments::BenchInstrumentTargets::ScopeOnly => {
                native_instruments::BenchInstrumentTargets::from_sections(
                    current.includes_wavegen(),
                    true,
                )
            }
            native_instruments::BenchInstrumentTargets::Both => {
                native_instruments::BenchInstrumentTargets::Both
            }
        };
        let stamp = self.supervisor.pump_bench_state().updated_unix_ms;
        self.supervisor.set_bench_auto_setup(targets, preset);
        self.pending_bench_apply = Some((targets, stamp, Instant::now()));
        self.wake_event_loop();
        self.status = match target {
            native_instruments::BenchInstrumentTargets::WavegenOnly => {
                "Applying waveform generator settings with output off…".into()
            }
            native_instruments::BenchInstrumentTargets::ScopeOnly => {
                "Applying oscilloscope settings…".into()
            }
            native_instruments::BenchInstrumentTargets::Both => {
                "Applying bench instrument settings…".into()
            }
            native_instruments::BenchInstrumentTargets::None => return,
        };
        cx.notify();
    }

    pub(crate) fn toggle_shaker_amplifier_power(&mut self, cx: &mut Context<'_, Self>) {
        self.shaker_amplifier_power = match self.shaker_amplifier_power {
            ShakerAmplifierPower::Off => ShakerAmplifierPower::On,
            ShakerAmplifierPower::On => ShakerAmplifierPower::Off,
        };
        self.status = match self.shaker_amplifier_power {
            ShakerAmplifierPower::On => {
                "Power amplifier marked ON. Confirm live needle travel and smooth motion before recording."
                    .into()
            }
            ShakerAmplifierPower::Off => {
                "Power amplifier marked OFF. The shaker needle receives no drive power.".into()
            }
        };
        cx.notify();
    }

    pub(crate) fn adjust_needle_scope_zoom(
        &mut self,
        axis: needle_view::ScopeZoomAxis,
        zoom_in: bool,
        cx: &mut Context<'_, Self>,
    ) {
        if self.close_state.borrow().blocks_actions() {
            return;
        }
        if self.command_state.recording_active() == Some(true)
            || self.supervisor.is_recording_preparation_active()
            || self.supervisor.calibrated_recording().is_active()
        {
            self.status = "Stop recording and calibration before changing scope zoom.".into();
            cx.notify();
            return;
        }
        let updated = match try_lock_preferences(&self.preferences) {
            Ok(mut preferences) => {
                let preset = preferences.bench_preset();
                let mut scope = preset.scope;
                match axis {
                    needle_view::ScopeZoomAxis::VerticalScale => {
                        scope.ch4_scale_v_per_div =
                            needle_view::step_scope_ch4_scale(scope.ch4_scale_v_per_div, zoom_in);
                    }
                    needle_view::ScopeZoomAxis::Timebase => {
                        scope.timebase_scale_s_per_div = needle_view::step_scope_timebase(
                            scope.timebase_scale_s_per_div,
                            zoom_in,
                        );
                    }
                }
                let next_preset = native_instruments::BenchPreset { scope, ..preset };
                match preferences.changed(settings::SettingsChanges {
                    bench_preset: Some(next_preset),
                    ..Default::default()
                }) {
                    Ok(changed) => {
                        *preferences = changed;
                        Ok(scope)
                    }
                    Err(error) => Err(PreferencesUpdateError::Validation(error)),
                }
            }
            Err(error) => Err(PreferencesUpdateError::Lock(error)),
        };
        match updated {
            Ok(scope) => {
                let shared = self.preferences.clone();
                let preferences_path = self.preferences_path.clone();
                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            settings::Settings::save_shared_to(&shared, &preferences_path)
                        })
                        .await;
                    if let Err(error) = result
                        && let Err(update_error) = this.update(cx, |this, cx| {
                            this.status = format!(
                                "Scope zoom changed, but settings could not be saved: {error}. Open Settings to review it."
                            );
                            cx.notify();
                        })
                    {
                        report_detached_ui_update("scope zoom save failure update", update_error);
                    }
                })
                .detach();
                self.apply_bench_instrument(
                    native_instruments::BenchInstrumentTargets::ScopeOnly,
                    cx,
                );
                self.status = format!(
                    "Scope CH4 {:.3} V/div, {:.3} s/div. Applying…",
                    scope.ch4_scale_v_per_div, scope.timebase_scale_s_per_div
                );
                cx.notify();
            }
            Err(error) => {
                self.status = format!("Couldn't change scope zoom: {error}");
                cx.notify();
            }
        }
    }

    pub(crate) fn activate_apparatus_status(
        &mut self,
        kind: ui_design::ApparatusKind,
        cx: &mut Context<'_, Self>,
    ) {
        if self.close_state.borrow().blocks_actions() {
            return;
        }
        let snapshot = self.supervisor.snapshot();
        let connection = ui_design::CameraConnectionState::from_snapshot(&snapshot);
        let camera_running =
            matches!(snapshot.phase, Phase::Running) && snapshot.source == Some(Source::Camera);
        let recording_busy = self.command_state.recording_active() == Some(true)
            || self.supervisor.is_recording_preparation_active()
            || self.supervisor.calibrated_recording().is_active();
        match kind {
            ui_design::ApparatusKind::Evk4Preview => match connection {
                ui_design::CameraConnectionState::Connected => {
                    if self.command_state.preview_pending() {
                        return;
                    }
                    let paused = self.command_state.preview_paused() == Some(true);
                    self.toggle_preview(cx);
                    self.status = if paused {
                        "Resuming camera preview…".into()
                    } else {
                        "Pausing camera preview…".into()
                    };
                }
                ui_design::CameraConnectionState::Connecting
                | ui_design::CameraConnectionState::Disconnecting => return,
                ui_design::CameraConnectionState::Disconnected
                | ui_design::CameraConnectionState::Failed => {
                    if recording_busy {
                        self.status =
                            "Stop recording or calibration before starting the camera preview."
                                .into();
                    } else {
                        self.connect_camera(cx);
                    }
                }
            },
            ui_design::ApparatusKind::PiezoContact => {
                if recording_busy {
                    self.status =
                        "Stop recording or calibration before reconnecting the piezo.".into();
                } else if camera_running {
                    self.reconnect_piezo(cx);
                } else if !matches!(snapshot.phase, Phase::Starting | Phase::Stopping) {
                    self.connect_camera(cx);
                    self.status = "Reconnecting EVK4 preview and piezo contact…".into();
                }
            }
            ui_design::ApparatusKind::Wavegen => {
                self.apply_bench_instrument(
                    native_instruments::BenchInstrumentTargets::WavegenOnly,
                    cx,
                );
                return;
            }
            ui_design::ApparatusKind::Scope => {
                self.apply_bench_instrument(
                    native_instruments::BenchInstrumentTargets::ScopeOnly,
                    cx,
                );
                return;
            }
        }
        cx.notify();
    }

    pub(crate) fn reconnect_all_hardware(&mut self, cx: &mut Context<'_, Self>) {
        if self.close_state.borrow().blocks_actions() {
            return;
        }
        let recording_busy = self.command_state.recording_active() == Some(true)
            || self.supervisor.is_recording_preparation_active()
            || self.supervisor.calibrated_recording().is_active();
        if recording_busy {
            self.status = "Stop recording or calibration before reconnecting hardware.".into();
            cx.notify();
            return;
        }
        let preset = match with_preferences(&self.preferences, settings::Settings::bench_preset) {
            Ok(preset) => preset,
            Err(error) => {
                self.status = error.to_string();
                cx.notify();
                return;
            }
        };
        self.supervisor
            .set_bench_auto_setup(native_instruments::BenchInstrumentTargets::Both, preset);
        if let Some(Err(error)) =
            self.reconcile_hardware_connections(HardwareReconcileTrigger::ReconnectAll, cx)
        {
            self.status = error.to_string();
            cx.notify();
            return;
        }
        self.wake_event_loop();
        self.status = "Reconnecting camera, piezo, wavegen and scope…".into();
        cx.notify();
    }

    pub(crate) fn reconnect_piezo(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(result) =
            self.reconcile_hardware_connections(HardwareReconcileTrigger::PiezoReconnect, cx)
        {
            self.status = match result {
                Ok(()) => "Looking for the piezo device on USB…".into(),
                Err(error) => error.to_string(),
            };
            cx.notify();
        }
        self.wake_event_loop();
    }

    pub(crate) fn resume_camera_discovery(&mut self, cx: &mut Context<'_, Self>) {
        if self.camera_usb_event_pending
            && !self.camera_worker_active()
            && !self.close_state.borrow().blocks_actions()
        {
            if let Some(Err(error)) = self.reconcile_hardware_connections(
                HardwareReconcileTrigger::PendingCameraDiscovery,
                cx,
            ) {
                self.status = error.to_string();
                cx.notify();
            }
            self.wake_event_loop();
        }
    }

    pub(crate) fn choose_output(&mut self, cx: &mut Context<'_, Self>) {
        if matches!(
            self.supervisor.snapshot().phase,
            Phase::Starting | Phase::Running | Phase::Stopping
        ) {
            return;
        }
        self.status = "Choose a folder for new recordings…".into();
        let selected = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose recording destination".into()),
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let selection = selected.await;
            if let Err(error) = this.update(cx, |this, cx| {
                match selection {
                    Ok(Ok(Some(paths))) => match paths.as_slice() {
                        [path] => {
                            let updated = match try_lock_preferences(&this.preferences) {
                                Ok(mut preferences) => {
                                    match preferences.changed(settings::SettingsChanges {
                                        output_dir: Some(path.clone()),
                                        ..Default::default()
                                    }) {
                                        Ok(changed) => {
                                            *preferences = changed;
                                            Ok(())
                                        }
                                        Err(error) => Err(PreferencesUpdateError::Validation(error)),
                                    }
                                }
                                Err(error) => Err(PreferencesUpdateError::Lock(error)),
                            };
                            match updated {
                                Ok(()) => {
                                    this.status = "Saving the new folder…".into();
                                    let shared = this.preferences.clone();
                                    let preferences_path = this.preferences_path.clone();
                                    cx.spawn(async move |this, cx| {
                                        let result = cx.background_executor().spawn(async move { settings::Settings::save_shared_to(&shared, &preferences_path) }).await;
                                        if let Err(error) = this.update(cx, |this, cx| {
                                            this.status = match result {
                                                Ok(()) => "Recordings will be saved in the new folder.".into(),
                                                Err(error) => format!("Folder changed, but the setting couldn't be saved: {error}. Open Settings to review it."),
                                            };
                                            cx.notify();
                                        }) {
                                            report_detached_ui_update("output folder save update", error);
                                        }
                                    }).detach();
                                }
                                Err(error) => {
                                    this.status = format!("Folder was not changed: {error}");
                                }
                            }
                        }
                        _ => this.status = "Choose one folder.".into(),
                    },
                    Ok(Ok(None)) => this.status = "No folder chosen.".into(),
                    Ok(Err(error)) => {
                        this.status = format!("Couldn't open the folder picker: {error}. Try again.");
                    }
                    Err(error) => this.status = format!("The folder picker closed: {error}. Try again."),
                }
                cx.notify();
            }) {
                report_detached_ui_update("choose output update", error);
            }
        })
        .detach();
    }

    pub(crate) fn observe_settings(
        &mut self,
        settings: &Entity<settings::SettingsWindow>,
        cx: &mut Context<'_, Self>,
    ) {
        self.settings_subscription = Some(cx.subscribe(
            settings,
            |this, _, event: &settings::SettingsChanged, cx| {
                let (theme, centre_view) = match with_preferences(&this.preferences, |settings| {
                    (settings.theme(), settings.default_centre_view())
                }) {
                    Ok(settings) => settings,
                    Err(error) => {
                        this.status = error.to_string();
                        cx.notify();
                        return;
                    }
                };
                cx.set_window_appearance(theme.appearance());
                this.set_centre_view(centre_view);
                this.sync_agent_bridge();
                if event.bench_changed {
                    if let Err(error) = this.sync_bench_setup() {
                        this.status = error.to_string();
                        cx.notify();
                    }
                }
                match this.sync_voice_listener(VoiceListenerTrigger::Explicit) {
                    Ok(_) => {}
                    Err(error) => {
                        this.status = error.to_string();
                        cx.notify();
                    }
                }
                let snapshot = this.supervisor.snapshot();
                this.sync_replay_panel(&snapshot, cx);
                this.reconcile_camera_auto_connect_with_snapshot(&snapshot, cx);
                this.reconcile_auto_calibration(&snapshot, cx);
                this.wake_event_loop();
                cx.notify();
            },
        ));
    }

    pub(crate) fn build_settings_window_task(
        &self,
        cx: &mut App,
    ) -> Task<gpui::Result<WindowHandle<SettingsShell>>> {
        let shared = self.preferences.clone();
        let recovery = self
            .settings_recovery_path
            .clone()
            .zip(self.settings_load_warning.clone());
        let display = display_capabilities::main_display();
        let (settings_width, settings_height) =
            settings_window_size(display.visible_width as f32, display.visible_height as f32);
        let settings_bounds =
            Bounds::centered(None, size(px(settings_width), px(settings_height)), cx);
        gpui_task::open_window_task(
            cx,
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(settings_bounds)),
                window_min_size: Some(size(
                    px(ui_design::SETTINGS_MIN_WIDTH),
                    px(ui_design::SETTINGS_MIN_HEIGHT),
                )),
                titlebar: Some(TitlebarOptions {
                    title: Some("Settings".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                let settings =
                    cx.new(|cx| settings::SettingsWindow::new(shared, recovery, window, cx));
                cx.new(|_| SettingsShell {
                    settings,
                    _bounds_subscription: None,
                })
            },
        )
    }

    pub(crate) fn attach_settings_observer(
        &mut self,
        handle: WindowHandle<SettingsShell>,
        cx: &mut Context<'_, Self>,
    ) {
        match handle.read(cx) {
            Ok(shell) => {
                let settings = shell.settings.clone();
                self.observe_settings(&settings, cx);
            }
            Err(error) => report_detached_ui_update("settings observer read", error),
        }
        if let Some(group) = self.pending_settings_highlight.take() {
            if let Err(error) = handle.update(cx, |shell, _, cx| {
                shell
                    .settings
                    .update(cx, |settings, cx| settings.highlight_group(group, cx));
            }) {
                report_detached_ui_update("settings highlight update", error);
            }
        }
        if runtime_probe::enabled() {
            runtime_probe::notify();
        }
    }

    pub(crate) fn show_settings(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(handle) = self.settings_handle.live_handle(cx) {
            if let Err(error) = handle.update(cx, |_, window, _| window.activate_window()) {
                report_detached_ui_update("settings activation", error);
            }
            if runtime_probe::enabled() {
                runtime_probe::notify();
            }
            return;
        }
        let Some(ticket) = self.settings_handle.begin_opening() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let open_task = match this.update(cx, |this, cx| {
                this.settings_handle
                    .is_ticket_active(ticket)
                    .then(|| this.build_settings_window_task(cx))
            }) {
                Ok(open_task) => open_task,
                Err(error) => {
                    report_detached_ui_update("settings opening task update", error);
                    return;
                }
            };
            let Some(open_task) = open_task else {
                return;
            };
            let result = open_task.await;
            let handled = this.update(cx, |this, cx| match &result {
                Ok(handle) => {
                    if this.settings_handle.finish_opening(ticket, *handle) {
                        this.attach_settings_observer(*handle, cx);
                    } else if let Err(error) =
                        handle.update(cx, |_, window, _| window.remove_window())
                    {
                        report_detached_ui_update("stale settings window removal", error);
                    }
                }
                Err(error) => {
                    this.settings_handle.fail_opening(ticket);
                    this.status = format!("Couldn't open Settings: {error}. Try again.");
                    cx.notify();
                }
            });
            if let Err(error) = handled {
                report_detached_ui_update("settings UI update", error);
                if let Ok(handle) = result
                    && let Err(error) = handle.update(cx, |_, window, _| window.remove_window())
                {
                    report_detached_ui_update("orphaned settings window removal", error);
                }
            }
        })
        .detach();
    }

    pub(crate) fn show_camera_controls(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(handle) = self.camera_controls_handle.live_handle(cx) {
            if let Err(error) = handle.update(cx, |_, window, _| window.activate_window()) {
                report_detached_ui_update("camera controls activation", error);
            }
            return;
        }
        let Some(ticket) = self.camera_controls_handle.begin_opening() else {
            return;
        };
        let supervisor = self.supervisor.clone();
        cx.spawn(async move |this, cx| {
            let open_task = match this.update(cx, |this, cx| {
                this.camera_controls_handle
                    .is_ticket_active(ticket)
                    .then(|| device_controls_ui::open_window_task(supervisor, cx))
            }) {
                Ok(open_task) => open_task,
                Err(error) => {
                    report_detached_ui_update("camera controls opening task update", error);
                    return;
                }
            };
            let Some(open_task) = open_task else {
                return;
            };
            let result = open_task.await;
            let handled = this.update(cx, |this, cx| match &result {
                Ok(handle) => {
                    if !this.camera_controls_handle.finish_opening(ticket, *handle) {
                        if let Err(error) = handle.update(cx, |_, window, _| window.remove_window())
                        {
                            report_detached_ui_update(
                                "stale camera controls window removal",
                                error,
                            );
                        }
                    }
                }
                Err(error) => {
                    this.camera_controls_handle.fail_opening(ticket);
                    this.status = format!("Could not open camera controls: {error}");
                    cx.notify();
                }
            });
            if let Err(error) = handled {
                report_detached_ui_update("camera controls UI update", error);
                if let Ok(handle) = result
                    && let Err(error) = handle.update(cx, |_, window, _| window.remove_window())
                {
                    report_detached_ui_update("orphaned camera controls window removal", error);
                }
            }
        })
        .detach();
    }

    pub(crate) fn palette_bench_darkening(&self) -> Result<bool, UiStateLockError> {
        with_preferences(&self.preferences, |preferences| {
            preferences.darken_bench_displays()
        })
    }

    pub(crate) fn palette_auto_setup_bench(&self) -> Result<bool, UiStateLockError> {
        with_preferences(&self.preferences, |preferences| {
            preferences.auto_setup_bench()
        })
    }

    pub(crate) fn palette_context(
        &self,
    ) -> Result<command_palette::PaletteContext, UiStateLockError> {
        Ok(command_palette::PaletteContext {
            bench_darkening: self.palette_bench_darkening()?,
            auto_setup_bench: self.palette_auto_setup_bench()?,
            recording: command_palette::CommandRecordingState::resolve(
                self.supervisor.is_recording_preparation_active(),
                self.command_state.recording_active() == Some(true),
            ),
        })
    }

    pub(crate) fn palette_entries_for(
        &self,
        state: &command_palette::CommandPaletteState,
    ) -> Result<Vec<command_palette::PaletteEntry>, UiStateLockError> {
        Ok(command_palette::entries(
            &state.query,
            self.palette_context()?,
        ))
    }

    pub(crate) fn open_settings_group(
        &mut self,
        group: settings::SettingsGroup,
        cx: &mut Context<'_, Self>,
    ) {
        self.pending_settings_highlight = Some(group);
        self.show_settings(cx);
        if let Some(handle) = self.settings_handle.live_handle(cx) {
            if let Err(error) = handle.update(cx, |shell, _, cx| {
                shell.settings.update(cx, |settings, cx| {
                    settings.highlight_group(group, cx);
                });
            }) {
                report_detached_ui_update("settings group highlight update", error);
            }
            self.pending_settings_highlight = None;
        }
    }

    pub(crate) fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.command_palette = Some(command_palette::CommandPaletteState::new());
        let focus_handle = self.command_palette_focus.clone();
        window.focus(&focus_handle, cx);
        cx.notify();
    }

    pub(crate) fn toggle_command_palette(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.command_palette.is_some() {
            self.command_palette = None;
            let focus_handle = self.focus_handle.clone();
            window.focus(&focus_handle, cx);
            cx.notify();
        } else {
            self.open_command_palette(window, cx);
        }
    }

    pub(crate) fn command_palette_slash_shortcut(event: &KeyDownEvent) -> bool {
        if event.is_held {
            return false;
        }
        let modifiers = event.keystroke.modifiers;
        if modifiers.platform || modifiers.control || modifiers.alt || modifiers.shift {
            return false;
        }
        event.keystroke.key == "/" || event.keystroke.key_char.as_deref() == Some("/")
    }

    pub(crate) fn activate_palette_entry(
        &mut self,
        action: command_palette::PaletteAction,
        cx: &mut Context<'_, Self>,
    ) {
        use crate::command_palette::PaletteAction;
        match action {
            PaletteAction::OpenSettingsGroup(group) => {
                self.open_settings_group(group, cx);
            }
            PaletteAction::ToggleBenchDisplays => self.toggle_bench_displays(cx),
            PaletteAction::ToggleAutoSetupBench => {
                self.toggle_bench_section(BenchSectionToggle::MasterAutoSetup, cx)
            }
            PaletteAction::ToggleRecording => {
                if self.supervisor.is_recording_preparation_active() {
                    self.cancel_recording_preparation(cx);
                } else if self.command_state.recording_active() == Some(true) {
                    self.stop_recording(cx);
                } else if let Err(message) = self.start_recording(cx) {
                    self.status = message;
                    cx.notify();
                }
            }
            PaletteAction::TogglePreview => self.toggle_preview(cx),
            PaletteAction::SetCentreView(view) => {
                self.set_centre_view(view);
            }
            PaletteAction::OpenCameraControls => self.show_camera_controls(cx),
            PaletteAction::FitPreview => self.fit_preview(cx),
            PaletteAction::ToggleRerun => self.toggle_rerun(cx),
        }
        self.command_palette = None;
        cx.notify();
    }

    pub(crate) fn activate_palette_entry_at(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        let Some(state) = self.command_palette.clone() else {
            return;
        };
        let palette_entries = match self.palette_entries_for(&state) {
            Ok(entries) => entries,
            Err(error) => {
                self.status = error.to_string();
                cx.notify();
                return;
            }
        };
        if let Some(entry) = palette_entries.get(index) {
            let action = entry.action;
            self.activate_palette_entry(action, cx);
        }
    }
}

impl CaptureWindow {
    pub(crate) fn playback_shortcuts(
        &self,
    ) -> Result<playback_shortcuts::PlaybackShortcuts, UiStateLockError> {
        with_preferences(&self.preferences, |settings| {
            settings.playback_shortcuts().clone()
        })
    }

    pub(crate) fn dispatch_playback_shortcut(
        &mut self,
        action: playback_shortcuts::PlaybackAction,
        cx: &mut Context<'_, Self>,
    ) {
        use crate::playback_shortcuts::PlaybackAction;
        match action {
            PlaybackAction::ToggleLoop => self.toggle_replay_loop(cx),
            PlaybackAction::SetInPoint => self
                .replay_analysis
                .update(cx, |panel, cx| panel.request_set_in_point(cx)),
            PlaybackAction::SetOutPoint => self
                .replay_analysis
                .update(cx, |panel, cx| panel.request_set_out_point(cx)),
            PlaybackAction::ClearRange => self
                .replay_analysis
                .update(cx, |panel, cx| panel.request_clear_range(cx)),
            action => self
                .replay_analysis
                .update(cx, |panel, cx| panel.activate_playback_shortcut(action, cx)),
        }
    }

    pub(crate) fn fit_preview(&mut self, cx: &mut Context<'_, Self>) {
        self.preview_view.borrow_mut().reset();
        let updated = match try_lock_preferences(&self.preferences) {
            Ok(mut preferences) => {
                match preferences.changed(settings::SettingsChanges {
                    fit_to_window: Some(true),
                    ..Default::default()
                }) {
                    Ok(changed) => {
                        *preferences = changed;
                        Ok(())
                    }
                    Err(error) => Err(PreferencesUpdateError::Validation(error)),
                }
            }
            Err(error) => Err(PreferencesUpdateError::Lock(error)),
        };
        if let Err(error) = updated {
            self.status = format!("Couldn't change the preview setting: {error}");
            cx.notify();
            return;
        }
        let shared = self.preferences.clone();
        let preferences_path = self.preferences_path.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(
                    async move { settings::Settings::save_shared_to(&shared, &preferences_path) },
                )
                .await;
            if let Err(error) = result
                && let Err(update_error) = this.update(cx, |this, cx| {
                    this.status = format!(
                        "Couldn't save the preview setting: {error}. Open Settings to review it."
                    );
                    cx.notify();
                })
            {
                report_detached_ui_update("preview setting save failure update", update_error);
            }
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn zoom_preview(
        &mut self,
        factor: f32,
        anchor: Option<(f32, f32)>,
        cx: &mut Context<'_, Self>,
    ) {
        let mut view = self.preview_view.borrow_mut();
        let Some(bounds) = view.bounds else {
            return;
        };
        let Some(base) = view.base_rect(bounds) else {
            return;
        };
        let next_zoom = (view.zoom * factor).clamp(event_view::MIN_ZOOM, event_view::MAX_ZOOM);
        view.pan = anchor.map_or_else(
            || view.pan,
            |(x, y)| {
                event_view::pan_for_cursor(
                    base,
                    event_view::Viewport {
                        width: bounds.size.width.into(),
                        height: bounds.size.height.into(),
                    },
                    view.zoom,
                    view.pan,
                    next_zoom,
                    (x, y),
                )
            },
        );
        view.zoom = next_zoom;
        view.clamp();
        drop(view);
        cx.notify();
    }

    pub(crate) fn pan_preview(&mut self, dx: f32, dy: f32, cx: &mut Context<'_, Self>) {
        let mut view = self.preview_view.borrow_mut();
        view.pan.0 += dx;
        view.pan.1 += dy;
        view.clamp();
        drop(view);
        cx.notify();
    }

    pub(crate) fn reset_preview_view(&mut self) {
        self.preview_view.borrow_mut().reset();
        self.preview_focus_mode = false;
    }

    pub(crate) fn output_folder(&mut self, cx: &mut Context<'_, Self>) {
        let folder = match try_lock_preferences(&self.preferences) {
            Ok(preferences) => preferences.output_dir().to_path_buf(),
            Err(error) => {
                self.status = error.to_string();
                cx.notify();
                return;
            }
        };
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { output_folder::open(folder) })
                .await;
            if let Err(error) = result
                && let Err(update_error) = this.update(cx, |this, cx| {
                    this.status = format!(
                        "Couldn't open the recordings folder. {error} Check the destination in Settings."
                    );
                    cx.notify();
                })
            {
                report_detached_ui_update("output folder open failure update", update_error);
            }
        })
        .detach();
    }

    pub(crate) fn user_guidance_text(&self, snapshot: &Snapshot) -> String {
        let mut parts = Vec::new();
        if !self.status.is_empty() {
            parts.push(self.status.clone());
        }
        if !snapshot.message.is_empty()
            && !parts.iter().any(|part| part.contains(&snapshot.message))
        {
            parts.push(snapshot.message.clone());
        }
        if let Some(message) = self.command_state.message() {
            let normalized = normalize_sentence_joins(message);
            if !parts
                .iter()
                .any(|part| part.contains(message) || part.contains(&normalized))
            {
                parts.push(normalized);
            }
        }
        if let Some(diagnostic) =
            session_diagnostics::SessionDiagnostic::primary(&snapshot.session_errors)
        {
            let mut line = format!("{} {}", diagnostic.title(), diagnostic.cause());
            let recovery = diagnostic.recovery();
            if !recovery.trim().is_empty() {
                line.push(' ');
                line.push_str(recovery);
            }
            parts.push(normalize_sentence_joins(&line));
        }
        if let Some(preview_error) = self.preview_errors.borrow().message() {
            parts.push(normalize_sentence_joins(&preview_error));
        }
        if let Some(warning) = self.settings_load_warning.as_ref() {
            parts.push(format!("Settings: {warning}"));
        }
        if !self.shaker_amplifier_power.is_on() {
            parts.push(
                "Power amplifier is marked OFF or not confirmed. Switch the external amplifier ON before driving the shaker needle."
                    .into(),
            );
        }
        if parts.is_empty() {
            "No active session guidance.".to_owned()
        } else {
            parts.join("\n")
        }
    }

    pub(crate) fn copy_diagnostics(&self, cx: &mut App) {
        let s = self.supervisor.snapshot();
        let bench = self.supervisor.bench_state();
        let targets = self.effective_bench_targets();
        let guidance = self.user_guidance_text(&s);
        let technical =
            technical_diagnostics_text(&s, self.source_mode.session_source(), &bench, targets);
        let text = format!(
            "Prophesee Capture diagnostics\n\nUser guidance\n{guidance}\n\nTechnical details\n{technical}"
        );
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    pub(crate) fn prepare_shutdown(&mut self) {
        self.pending_launch = None;
        self.provenance.cancel();
        self.camera_discovery.cancel();
        self.camera_discovery_task = None;
        self.camera_usb_reconcile_pending = false;
        self.idle_sleep_guard = None;
        self.idle_sleep_task = None;
        self.bridge_command_queue.close();
    }

    pub(crate) fn close_when_stopped(
        &mut self,
        window: &mut Window,
        cx: &mut App,
        intent: ShutdownIntent,
    ) {
        self.prepare_shutdown();
        begin_close_when_stopped(
            self.supervisor.clone(),
            self.replay_analysis.read(cx).native_jobs(),
            &self.close_state,
            window,
            cx,
            intent,
            native_termination::WINDOW_CLOSE_TIMEOUT,
        );
    }

    pub(crate) fn handle_window_closed(&mut self, closed_id: gpui::WindowId) {
        if self
            .settings_handle
            .active_handle()
            .is_some_and(|handle| handle.window_id() == closed_id)
        {
            let _closed = self.settings_handle.close();
        }
        if self
            .camera_controls_handle
            .active_handle()
            .is_some_and(|handle| handle.window_id() == closed_id)
        {
            let _closed = self.camera_controls_handle.close();
        }
        if self
            .recording_context_handle
            .active_handle()
            .is_some_and(|handle| handle.window_id() == closed_id)
        {
            let _closed = self.recording_context_handle.close();
        }
        if self
            .provenance
            .active_handle()
            .is_some_and(|handle| handle.window_id() == closed_id)
        {
            self.provenance.clear_handle();
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn preview_is_paused(&self) -> bool {
        self.command_state.preview_paused() == Some(true)
    }

    pub(crate) fn sync_bench_setup(&self) -> Result<(), UiStateLockError> {
        let requirements = self.hardware_requirements()?;
        self.supervisor.sync_bench_requirements(requirements.bench);
        self.wake_event_loop();
        Ok(())
    }

    pub(crate) fn active_centre_panes(&self) -> CentrePaneList {
        self.centre_panes.panes(self.centre_view)
    }

    pub(crate) fn set_centre_view(&mut self, view: CentreView) {
        if view == CentreView::Split {
            let fallback = CentrePaneKind::from_centre_view(self.centre_view)
                .unwrap_or(CentrePaneKind::Events);
            self.centre_panes.ensure_split_has_two(fallback);
        }
        self.centre_view = view;
        self.wake_event_loop();
    }

    pub(crate) fn add_centre_pane(&mut self, kind: CentrePaneKind) {
        if self.centre_view == CentreView::Split {
            self.centre_panes.add(kind);
            self.wake_event_loop();
            return;
        }
        let Some(current) = CentrePaneKind::from_centre_view(self.centre_view) else {
            self.centre_panes = CentrePaneLayout::default();
            self.centre_view = CentreView::Split;
            self.wake_event_loop();
            return;
        };
        if current != kind {
            self.centre_panes.set_split_pair(current, kind);
            self.centre_view = CentreView::Split;
            self.wake_event_loop();
        }
    }

    pub(crate) fn remove_centre_pane(&mut self, kind: CentrePaneKind) {
        if self.centre_view != CentreView::Split {
            return;
        }
        let remaining = self.centre_panes.remove(kind);
        if remaining == 1 {
            let only = self
                .centre_panes
                .split_slice()
                .first()
                .copied()
                .unwrap_or(CentrePaneKind::Events);
            self.centre_view = only.centre_view();
        } else if remaining == 0 {
            self.centre_panes = CentrePaneLayout::default();
            self.centre_view = CentreView::Events;
        }
        self.wake_event_loop();
    }

    pub(crate) fn place_centre_pane_on_slot(&mut self, kind: CentrePaneKind, slot_index: usize) {
        if self.centre_view == CentreView::Split {
            self.centre_panes.place_at(kind, slot_index);
            self.wake_event_loop();
        } else {
            self.add_centre_pane(kind);
        }
    }

    pub(crate) fn set_needle_scope_channel(
        &mut self,
        channel: native_instruments::ScopeChannel,
        cx: &mut Context<'_, Self>,
    ) {
        let updated = match try_lock_preferences(&self.preferences) {
            Ok(mut preferences) => match preferences.changed(settings::SettingsChanges {
                needle_scope_channel: Some(channel),
                ..Default::default()
            }) {
                Ok(changed) => {
                    *preferences = changed;
                    Ok(())
                }
                Err(error) => Err(PreferencesUpdateError::Validation(error)),
            },
            Err(error) => Err(PreferencesUpdateError::Lock(error)),
        };
        let channel_label = channel.label();
        self.wake_event_loop();
        match updated {
            Ok(()) => {
                if let Ok(mut state) = self.piezo_view.borrow().needle.try_borrow_mut() {
                    state.set_notice(needle_view::NeedleNotice::info(format!(
                        "LVDT source set to {channel_label}. Measurements now use {channel_label}."
                    )));
                }
                cx.notify();
                let shared = self.preferences.clone();
                let preferences_path = self.preferences_path.clone();
                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            settings::Settings::save_shared_to(&shared, &preferences_path)
                        })
                        .await;
                    if let Err(error) = this.update(cx, |this, cx| {
                        let notice = match result {
                            Ok(()) => needle_view::NeedleNotice::info(format!(
                                "LVDT source set to {channel_label} and saved."
                            )),
                            Err(error) => needle_view::NeedleNotice::warning(format!(
                                "LVDT source set to {channel_label}, but it could not be saved: {error}. Review Settings and retry."
                            )),
                        };
                        if let Ok(mut state) = this.piezo_view.borrow().needle.try_borrow_mut() {
                            state.set_notice(notice);
                        }
                        cx.notify();
                    }) {
                        report_detached_ui_update("needle scope save update", error);
                    }
                })
                .detach();
            }
            Err(error) => {
                if let Ok(mut state) = self.piezo_view.borrow().needle.try_borrow_mut() {
                    state.set_notice(needle_view::NeedleNotice::danger(format!(
                        "LVDT source was not changed. {error}"
                    )));
                }
                cx.notify();
            }
        }
    }

    pub(crate) fn save_needle_calibration(
        &mut self,
        calibration: needle_model::NeedleCalibration,
        cx: &mut Context<'_, Self>,
    ) {
        self.apply_needle_calibration_change(
            needle_model::CalibrationChange::Set(calibration),
            "Calibration applied and saved.",
            cx,
        );
    }

    pub(crate) fn clear_needle_calibration(&mut self, cx: &mut Context<'_, Self>) {
        self.apply_needle_calibration_change(
            needle_model::CalibrationChange::Clear,
            "Calibration cleared. Needle travel is locked.",
            cx,
        );
    }

    pub(crate) fn apply_needle_calibration_change(
        &mut self,
        change: needle_model::CalibrationChange,
        success_message: &'static str,
        cx: &mut Context<'_, Self>,
    ) {
        let updated = match try_lock_preferences(&self.preferences) {
            Ok(mut preferences) => match preferences.changed(settings::SettingsChanges {
                needle_calibration: Some(change),
                ..Default::default()
            }) {
                Ok(changed) => {
                    *preferences = changed;
                    Ok(())
                }
                Err(error) => Err(PreferencesUpdateError::Validation(error)),
            },
            Err(error) => Err(PreferencesUpdateError::Lock(error)),
        };
        self.wake_event_loop();
        match updated {
            Ok(()) => {
                if let Ok(mut state) = self.piezo_view.borrow().needle.try_borrow_mut() {
                    state.set_notice(needle_view::NeedleNotice::info(success_message));
                }
                let shared = self.preferences.clone();
                let preferences_path = self.preferences_path.clone();
                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            settings::Settings::save_shared_to(&shared, &preferences_path)
                        })
                        .await;
                    if let Err(error) = this.update(cx, |this, cx| {
                        let notice = match result {
                            Ok(()) => needle_view::NeedleNotice::info(success_message),
                            Err(error) => needle_view::NeedleNotice::warning(format!(
                                "Calibration active, but it could not be saved: {error}. Review Settings and retry."
                            )),
                        };
                        if let Ok(mut state) = this.piezo_view.borrow().needle.try_borrow_mut() {
                            state.set_notice(notice);
                        }
                        cx.notify();
                    }) {
                        report_detached_ui_update("needle calibration save update", error);
                    }
                })
                .detach();
            }
            Err(error) => {
                if let Ok(mut state) = self.piezo_view.borrow().needle.try_borrow_mut() {
                    state.set_notice(needle_view::NeedleNotice::danger(format!(
                        "Calibration was not applied. {error}"
                    )));
                }
                cx.notify();
            }
        }
    }

    pub(crate) fn toggle_bench_section(
        &mut self,
        section: BenchSectionToggle,
        cx: &mut Context<'_, Self>,
    ) {
        let updated = match try_lock_preferences(&self.preferences) {
            Ok(mut preferences) => {
                let changes = match section {
                    BenchSectionToggle::MasterAutoSetup => settings::SettingsChanges {
                        auto_setup_bench: Some(!preferences.auto_setup_bench()),
                        ..Default::default()
                    },
                    BenchSectionToggle::CameraConnect => settings::SettingsChanges {
                        auto_setup_camera_connect: Some(!preferences.auto_setup_camera_connect()),
                        ..Default::default()
                    },
                    BenchSectionToggle::HotPixelCalibration => settings::SettingsChanges {
                        auto_setup_hot_pixel_calibration: Some(
                            !preferences.auto_setup_hot_pixel_calibration(),
                        ),
                        ..Default::default()
                    },
                    BenchSectionToggle::Wavegen => settings::SettingsChanges {
                        auto_setup_wavegen: Some(!preferences.auto_setup_wavegen()),
                        ..Default::default()
                    },
                    BenchSectionToggle::Scope => settings::SettingsChanges {
                        auto_setup_scope: Some(!preferences.auto_setup_scope()),
                        ..Default::default()
                    },
                };
                match preferences.changed(changes) {
                    Ok(changed) => {
                        *preferences = changed;
                        true
                    }
                    Err(error) => {
                        self.status = format!("Couldn't update bench setup setting: {error}");
                        false
                    }
                }
            }
            Err(error) => {
                self.status = error.to_string();
                false
            }
        };
        if !updated {
            cx.notify();
            return;
        }
        if let Err(error) = self.sync_bench_setup() {
            self.status = error.to_string();
            cx.notify();
            return;
        }
        match section {
            BenchSectionToggle::CameraConnect => self.reconcile_camera_auto_connect(cx),
            BenchSectionToggle::MasterAutoSetup | BenchSectionToggle::HotPixelCalibration => {
                let snapshot = self.supervisor.snapshot();
                self.reconcile_auto_calibration(&snapshot, cx);
            }
            BenchSectionToggle::Wavegen | BenchSectionToggle::Scope => {}
        }
        let shared = self.preferences.clone();
        let preferences_path = self.preferences_path.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(
                    async move { settings::Settings::save_shared_to(&shared, &preferences_path) },
                )
                .await;
            if let Err(error) = result && let Err(update_error) = this.update(cx, |this, cx| {
                this.status = format!(
                    "Couldn't save the bench setup setting: {error}. Open Settings to review it."
                );
                cx.notify();
            }) {
                report_detached_ui_update("bench setup save update", update_error);
            }
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn reconcile_auto_calibration(
        &mut self,
        snapshot: &Snapshot,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        let should_calibrate = match with_preferences(&self.preferences, |preferences| {
            preferences.should_auto_calibrate_hot_pixels()
        }) {
            Ok(should_calibrate) => should_calibrate,
            Err(error) => {
                self.status = error.to_string();
                cx.notify();
                return false;
            }
        };
        let current_session_generation = snapshot
            .configuration_state
            .as_ref()
            .map_or(0, |state| state.session_generation);
        let camera_running = self.source_mode.session_source() == Source::Camera
            && snapshot.source == Some(Source::Camera)
            && snapshot.phase == Phase::Running;
        if !should_calibrate || !camera_running {
            if let Err(error) = self
                .auto_calibration
                .transition(AutoCalibrationEvent::SessionReset)
            {
                self.status = format!("Auto-calibration state could not reset: {error}");
                cx.notify();
                return true;
            }
            return false;
        }
        match self.auto_calibration {
            AutoCalibrationLifecycle::Requested {
                started_session_generation,
            } => {
                if !self.supervisor.calibrated_recording().is_active() {
                    let settled_generation =
                        current_session_generation.max(started_session_generation);
                    if let Err(error) =
                        self.auto_calibration
                            .transition(AutoCalibrationEvent::Settled {
                                session_generation: settled_generation,
                            })
                    {
                        self.status = format!("Auto-calibration state could not settle: {error}");
                        cx.notify();
                        return true;
                    }
                }
                false
            }
            AutoCalibrationLifecycle::Settled { .. } => false,
            AutoCalibrationLifecycle::Idle => {
                if self.close_state.borrow().blocks_actions()
                    || !snapshot.camera_ready
                    || current_session_generation == 0
                    || snapshot.device_capabilities.is_none()
                    || self.command_state.recording_active() == Some(true)
                    || !self.command_state.recording_can_start()
                    || self.supervisor.is_recording_preparation_active()
                    || self.supervisor.calibrated_recording().is_active()
                    || snapshot.hot_pixel.is_running()
                    || snapshot.pending_configuration_request.is_some()
                    || snapshot.pending_camera_reopen
                {
                    return false;
                }
                if snapshot.hot_pixel_calibration.is_current() {
                    if let Err(error) =
                        self.auto_calibration
                            .transition(AutoCalibrationEvent::AlreadyCurrent {
                                session_generation: current_session_generation,
                            })
                    {
                        self.status = format!(
                            "Current hot-pixel calibration could not update auto-calibration state: {error}"
                        );
                        cx.notify();
                        return true;
                    }
                    return false;
                }
                let accumulation_ms = match with_preferences(&self.preferences, |preferences| {
                    preferences.accumulation_ms()
                }) {
                    Ok(accumulation_ms) => accumulation_ms,
                    Err(error) => {
                        self.status = error.to_string();
                        cx.notify();
                        return false;
                    }
                };
                match self.supervisor.start_calibrated_recording(
                    "auto-calibration-preview".into(),
                    accumulation_ms,
                    HotPixelMaskSelection::Detected,
                    true,
                    false,
                ) {
                    Ok(()) => {
                        self.status = "Auto-calibrating hot pixels for connected camera…".into();
                        self.arm_calibrated_recording_deadline(cx);
                        if let Err(error) =
                            self.auto_calibration
                                .transition(AutoCalibrationEvent::RequestStarted {
                                    session_generation: current_session_generation,
                                })
                        {
                            self.status = format!(
                                "Auto-calibration started, but lifecycle rejected the request: {error}"
                            );
                            cx.notify();
                        }
                        true
                    }
                    Err(error) => {
                        if let Err(transition_error) =
                            self.auto_calibration
                                .transition(AutoCalibrationEvent::StartRejected {
                                    session_generation: current_session_generation,
                                })
                        {
                            self.status = format!(
                                "Auto hot-pixel calibration skipped: {error}; lifecycle rejected the rejection: {transition_error}"
                            );
                        } else {
                            self.status = format!("Auto hot-pixel calibration skipped: {error}");
                        }
                        cx.notify();
                        true
                    }
                }
            }
        }
    }

    pub(crate) fn toggle_bench_displays(&mut self, cx: &mut Context<'_, Self>) {
        let updated = match try_lock_preferences(&self.preferences) {
            Ok(mut preferences) => {
                let next = !preferences.darken_bench_displays();
                match preferences.changed(settings::SettingsChanges {
                    darken_bench_displays: Some(next),
                    ..Default::default()
                }) {
                    Ok(changed) => {
                        *preferences = changed;
                        Ok(())
                    }
                    Err(error) => Err(PreferencesUpdateError::Validation(error)),
                }
            }
            Err(error) => Err(PreferencesUpdateError::Lock(error)),
        };
        if let Err(error) = updated {
            self.status = format!("Couldn't update the bench display setting: {error}");
            cx.notify();
            return;
        }
        if let Err(error) = self.sync_bench_setup() {
            self.status = error.to_string();
            cx.notify();
            return;
        }
        let shared = self.preferences.clone();
        let preferences_path = self.preferences_path.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(
                    async move { settings::Settings::save_shared_to(&shared, &preferences_path) },
                )
                .await;
            if let Err(error) = result && let Err(update_error) = this.update(cx, |this, cx| {
                this.status = format!(
                    "Couldn't save the bench display setting: {error}. Open Settings to review it."
                );
                cx.notify();
            }) {
                report_detached_ui_update("bench display save update", update_error);
            }
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn toggle_voice_commands(&mut self, cx: &mut Context<'_, Self>) {
        let updated = match try_lock_preferences(&self.preferences) {
            Ok(mut preferences) => {
                let next = !preferences.voice_commands();
                match preferences.changed(settings::SettingsChanges {
                    voice_commands: Some(next),
                    ..Default::default()
                }) {
                    Ok(changed) => {
                        *preferences = changed;
                        Ok(())
                    }
                    Err(error) => Err(PreferencesUpdateError::Validation(error)),
                }
            }
            Err(error) => Err(PreferencesUpdateError::Lock(error)),
        };
        if let Err(error) = updated {
            self.status = format!("Couldn't update the voice commands setting: {error}");
            cx.notify();
            return;
        }
        let shared = self.preferences.clone();
        let preferences_path = self.preferences_path.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(
                    async move { settings::Settings::save_shared_to(&shared, &preferences_path) },
                )
                .await;
            if let Err(error) = result && let Err(update_error) = this.update(cx, |this, cx| {
                this.status = format!(
                    "Couldn't save the voice commands setting: {error}. Open Settings to review it."
                );
                cx.notify();
            }) {
                report_detached_ui_update("voice commands save update", update_error);
            }
        })
        .detach();
        match self.sync_voice_listener(VoiceListenerTrigger::Explicit) {
            Ok(_) => {}
            Err(error) => {
                self.status = error.to_string();
            }
        }
        cx.notify();
    }

    pub(crate) fn sync_voice_listener(
        &mut self,
        trigger: VoiceListenerTrigger,
    ) -> Result<bool, UiStateLockError> {
        let enabled = with_preferences(&self.preferences, |preferences| {
            preferences.voice_commands()
        })?;
        let lifecycle = std::mem::replace(
            &mut self.voice_listener,
            VoiceListenerLifecycle::Stopped { next_generation: 1 },
        );
        let fallback_next_generation = match &lifecycle {
            VoiceListenerLifecycle::Stopped { next_generation } => *next_generation,
            VoiceListenerLifecycle::Running { generation, .. }
            | VoiceListenerLifecycle::Stopping { generation, .. } => generation.saturating_add(1),
        };
        let mut changed = false;
        let next = (|| match lifecycle {
            VoiceListenerLifecycle::Stopped { next_generation } => {
                if enabled && trigger == VoiceListenerTrigger::Explicit {
                    changed = true;
                    self.spawn_voice_listener(next_generation)
                } else {
                    Ok(VoiceListenerLifecycle::Stopped { next_generation })
                }
            }
            VoiceListenerLifecycle::Running {
                generation,
                stop,
                child_pid,
                handle,
            } => {
                if handle.is_finished() {
                    changed = true;
                    match trigger {
                        VoiceListenerTrigger::Explicit if enabled => {
                            self.spawn_voice_listener(generation + 1)
                        }
                        _ => Ok(VoiceListenerLifecycle::Stopped {
                            next_generation: generation + 1,
                        }),
                    }
                } else if enabled {
                    Ok(VoiceListenerLifecycle::Running {
                        generation,
                        stop,
                        child_pid,
                        handle,
                    })
                } else {
                    changed = true;
                    stop.store(true, std::sync::atomic::Ordering::SeqCst);
                    voice_commands::wake_voice_listener(&self.voice_window_gate);
                    voice_commands::kill_child_in_slot(&child_pid);
                    Ok(VoiceListenerLifecycle::Stopping {
                        generation,
                        stop,
                        child_pid,
                        handle,
                    })
                }
            }
            VoiceListenerLifecycle::Stopping {
                generation,
                stop,
                child_pid,
                handle,
            } => {
                if handle.is_finished() {
                    changed = true;
                    if enabled {
                        self.spawn_voice_listener(generation + 1)
                    } else {
                        Ok(VoiceListenerLifecycle::Stopped {
                            next_generation: generation + 1,
                        })
                    }
                } else {
                    Ok(VoiceListenerLifecycle::Stopping {
                        generation,
                        stop,
                        child_pid,
                        handle,
                    })
                }
            }
        })();
        match next {
            Ok(next) => {
                self.voice_listener = next;
                Ok(changed)
            }
            Err(error) => {
                self.voice_listener = VoiceListenerLifecycle::Stopped {
                    next_generation: fallback_next_generation,
                };
                Err(error)
            }
        }
    }

    pub(crate) fn spawn_voice_listener(
        &mut self,
        generation: u64,
    ) -> Result<VoiceListenerLifecycle, UiStateLockError> {
        {
            let mut status = try_lock_voice_listener_status(&self.voice_listener_status)?;
            *status = voice_commands::VoiceListenerStatus::Listening;
        }
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let child_pid = std::sync::Arc::new(std::sync::Mutex::new(None));
        let thread_stop = stop.clone();
        let thread_child_pid = child_pid.clone();
        let thread_gate = self.voice_window_gate.clone();
        let status = self.voice_listener_status.clone();
        let queue = self.bridge_command_queue.clone();
        let queue_wake = self.bridge_command_queue.clone();
        let wake: voice_commands::VoiceWake = std::sync::Arc::new(move || queue_wake.notify());
        let thread_wake = wake.clone();
        let hex_binary = voice_commands::hex_binary();
        let spawned = std::thread::Builder::new()
            .name("voice-listener".into())
            .spawn(move || {
                struct VoiceThreadWakeGuard(voice_commands::VoiceWake);
                impl Drop for VoiceThreadWakeGuard {
                    fn drop(&mut self) {
                        (self.0)();
                    }
                }
                let _wake_guard = VoiceThreadWakeGuard(thread_wake.clone());
                let exit_code = voice_commands::listen_loop(
                    voice_commands::VoiceListenerContext {
                        hex_bin: &hex_binary,
                        stop: &thread_stop,
                        status: &status,
                        window_gate: &thread_gate,
                        child_pid: &thread_child_pid,
                        wake: Some(thread_wake),
                    },
                    move |intent| {
                        let receiver = queue.enqueue(intent.bridge_command().into());
                        match receiver.recv() {
                            Ok(outcome) if outcome.accepted => Ok("queued".to_owned()),
                            Ok(outcome) => Err(outcome.message),
                            Err(error) => {
                                Err(format!("voice command outcome unavailable: {error}"))
                            }
                        }
                    },
                    |_transcript| {},
                );
                if exit_code != 0 {
                    match try_lock_voice_listener_status(&status) {
                        Ok(mut status) => {
                            *status = voice_commands::VoiceListenerStatus::Failed(format!(
                                "voice listener exited with status {exit_code}"
                            ));
                        }
                        Err(error) => {
                            eprintln!("voice listener status update failed: {error}");
                        }
                    }
                }
            });
        match spawned {
            Ok(handle) => Ok(VoiceListenerLifecycle::Running {
                generation,
                stop,
                child_pid,
                handle,
            }),
            Err(error) => {
                let mut status = try_lock_voice_listener_status(&self.voice_listener_status)?;
                *status = voice_commands::VoiceListenerStatus::Failed(format!(
                    "failed to start voice listener: {error}"
                ));
                Ok(VoiceListenerLifecycle::Stopped {
                    next_generation: generation + 1,
                })
            }
        }
    }

    pub(crate) fn sync_agent_bridge(&mut self) {
        let developer = match with_preferences(&self.preferences, |preferences| {
            preferences.developer_mode()
        }) {
            Ok(developer) => developer,
            Err(error) => {
                self.status = error.to_string();
                return;
            }
        };
        let socket_path = agent_bridge::socket_path_from_env().or_else(|| {
            developer.then(|| {
                std::env::temp_dir()
                    .join("prophesee-capture-agent")
                    .join("bridge.sock")
            })
        });
        match socket_path {
            Some(path) if self.agent_bridge.is_none() => {
                match agent_bridge::AgentBridge::start(
                    self.supervisor.clone(),
                    path,
                    self.bridge_command_queue.clone(),
                ) {
                    Ok(bridge) => {
                        let socket_path = bridge.socket_path().to_path_buf();
                        self.agent_bridge = Some(bridge);
                        self.status =
                            format!("Agent bridge listening on {}", socket_path.display());
                    }
                    Err(error) => {
                        self.status = format!("Agent bridge unavailable: {error}");
                    }
                }
            }
            None if self.agent_bridge.is_some() => {
                self.agent_bridge = None;
            }
            _ => {}
        }
        self.wake_event_loop();
    }

    pub(crate) fn execute_bridge_command(
        &mut self,
        command: agent_bridge::BridgeCommand,
        cx: &mut Context<'_, Self>,
    ) -> (bool, String) {
        use crate::agent_bridge::BridgeCommand;
        match command {
            BridgeCommand::PausePreview => match self.command_state.preview_paused() {
                Some(true) => (false, "preview is already paused".into()),
                Some(false) => {
                    if self.command_state.preview_pending() {
                        (false, "preview command already pending".into())
                    } else {
                        self.toggle_preview(cx);
                        (true, "preview pause requested".into())
                    }
                }
                None => (false, "preview status isn't available yet".into()),
            },
            BridgeCommand::ResumePreview => match self.command_state.preview_paused() {
                Some(false) => (false, "preview is already running".into()),
                Some(true) => {
                    if self.command_state.preview_pending() {
                        (false, "preview command already pending".into())
                    } else {
                        self.toggle_preview(cx);
                        (true, "preview resume requested".into())
                    }
                }
                None => (false, "preview status isn't available yet".into()),
            },
            BridgeCommand::StartRerunStream => match self.command_state.rerun_command_target() {
                Some((_, true)) => {
                    self.toggle_rerun(cx);
                    (true, "rerun stream requested".into())
                }
                Some(_) => (false, "rerun stream is already enabled".into()),
                None => (false, "rerun stream is unavailable".into()),
            },
            BridgeCommand::StopRerunStream => match self.command_state.rerun_command_target() {
                Some((_, false)) => {
                    self.toggle_rerun(cx);
                    (true, "rerun stream stop requested".into())
                }
                Some(_) => (false, "rerun stream is not enabled".into()),
                None => (false, "rerun stream is unavailable".into()),
            },
            BridgeCommand::StartRecording => {
                if self.source_mode.session_source() == Source::Replay
                    || !matches!(self.supervisor.snapshot().phase, Phase::Running)
                    || !self.command_state.recording_can_start()
                    || self.supervisor.is_recording_preparation_active()
                    || self.supervisor.calibrated_recording().is_active()
                {
                    (false, "recording cannot start in the current state".into())
                } else {
                    match self.start_recording(cx) {
                        Ok(message) => (true, message),
                        Err(message) => (false, message),
                    }
                }
            }
            BridgeCommand::StopRecording => {
                if self.command_state.recording_phase()
                    == Some(capture_protocol::wire::RecordingPhase::Recording)
                    && !self.command_state.recording_pending()
                {
                    self.stop_recording(cx);
                    (true, "recording stop requested".into())
                } else {
                    (false, "no active recording".into())
                }
            }
        }
    }

    pub(crate) fn expire_pending_bench_apply(&mut self, bench_updated_unix_ms: u64) -> bool {
        if let Some((_, applied_stamp, started)) = self.pending_bench_apply
            && (bench_updated_unix_ms != applied_stamp
                || started.elapsed() > PENDING_BENCH_APPLY_TIMEOUT)
        {
            self.pending_bench_apply = None;
            true
        } else {
            false
        }
    }

    pub(crate) fn spawn_bridge_pump(&mut self, cx: &mut Context<'_, Self>) {
        let queue = self.bridge_command_queue.clone();
        let subscription = self.supervisor.subscribe();
        let last_voice_status = match try_lock_voice_listener_status(&self.voice_listener_status) {
            Ok(status) => Some(status.clone()),
            Err(error) => {
                self.status = error.to_string();
                cx.notify();
                None
            }
        };
        let initial_needle_visibility =
            self.show_event_view && self.active_centre_panes().contains(CentrePaneKind::Needle);
        let needle_visibility =
            std::rc::Rc::new(std::cell::Cell::new(Some(initial_needle_visibility)));
        let observed_needle_visibility = std::rc::Rc::clone(&needle_visibility);
        let visibility_subscription = cx.observe_self(move |this, _cx| {
            let active =
                this.show_event_view && this.active_centre_panes().contains(CentrePaneKind::Needle);
            if observed_needle_visibility.get() != Some(active) {
                observed_needle_visibility.set(Some(active));
                this.wake_event_loop();
            }
        });
        self._subscriptions.push(visibility_subscription);
        cx.spawn(async move |this, cx| {
            let mut state = BridgePumpState {
                needle: NeedleMeasurementPump::default(),
                last_voice_status,
                last_harvest_paint: None,
                last_harvest_discovery: None,
                last_bridge_fault: None,
            };
            let mut supervisor_open = true;
            loop {
                let generation = queue.generation();
                let deadline =
                    match this.update(cx, |this, cx| pump_bridge_tick(this, &mut state, cx)) {
                        Ok(deadline) => deadline,
                        Err(_) => break,
                    };
                if queue.is_closed() {
                    break;
                }
                enum PumpWake {
                    Queue,
                    Supervisor,
                    SupervisorClosed,
                    Deadline,
                }
                let wake = {
                    let mut queue_wait = Box::pin(queue.wait_since(generation));
                    let mut supervisor_wait =
                        supervisor_open.then(|| Box::pin(subscription.changed()));
                    let mut timer = deadline.map(|deadline| {
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        Box::pin(cx.background_executor().timer(remaining))
                    });
                    poll_fn(|poll_cx| {
                        if queue_wait.as_mut().poll(poll_cx).is_ready() {
                            return Poll::Ready(PumpWake::Queue);
                        }
                        if let Some(future) = supervisor_wait.as_mut()
                            && let Poll::Ready(changed) = future.as_mut().poll(poll_cx)
                        {
                            return Poll::Ready(if changed {
                                PumpWake::Supervisor
                            } else {
                                PumpWake::SupervisorClosed
                            });
                        }
                        if let Some(timer) = timer.as_mut()
                            && timer.as_mut().poll(poll_cx).is_ready()
                        {
                            return Poll::Ready(PumpWake::Deadline);
                        }
                        Poll::Pending
                    })
                    .await
                };
                if matches!(wake, PumpWake::SupervisorClosed) {
                    supervisor_open = false;
                }
                if !supervisor_open && queue.is_closed() {
                    break;
                }
            }
        })
        .detach();
    }

    pub(crate) fn harvest_agent_bridge(&self) {
        let Some(bridge) = &self.agent_bridge else {
            return;
        };
        let discovery = match self.camera_discovery.state() {
            camera_discovery::CameraDiscoveryState::Unknown => {
                Some(agent_bridge::CachedDiscovery::new(
                    agent_bridge::BridgeDiscoveryState::Unknown,
                    None,
                    Vec::new(),
                ))
            }
            camera_discovery::CameraDiscoveryState::Searching => {
                Some(agent_bridge::CachedDiscovery::new(
                    agent_bridge::BridgeDiscoveryState::Searching,
                    None,
                    Vec::new(),
                ))
            }
            camera_discovery::CameraDiscoveryState::Detected(cameras) => {
                Some(agent_bridge::CachedDiscovery::new(
                    agent_bridge::BridgeDiscoveryState::Detected,
                    None,
                    cameras
                        .iter()
                        .map(|camera| agent_bridge::CachedCamera {
                            display_name: camera.display_name.clone(),
                            serial: camera.serial.known().map(str::to_owned),
                            usb_speed: match camera.speed {
                                native_camera::CameraUsbSpeed::Unknown => {
                                    agent_bridge::BridgeUsbSpeed::Unknown
                                }
                                native_camera::CameraUsbSpeed::Low => {
                                    agent_bridge::BridgeUsbSpeed::Low
                                }
                                native_camera::CameraUsbSpeed::Full => {
                                    agent_bridge::BridgeUsbSpeed::Full
                                }
                                native_camera::CameraUsbSpeed::High => {
                                    agent_bridge::BridgeUsbSpeed::High
                                }
                                native_camera::CameraUsbSpeed::Super => {
                                    agent_bridge::BridgeUsbSpeed::Super
                                }
                                native_camera::CameraUsbSpeed::SuperPlus => {
                                    agent_bridge::BridgeUsbSpeed::SuperPlus
                                }
                            },
                            supported: matches!(
                                camera.support,
                                native_camera::CameraSupport::Supported
                            ),
                        })
                        .collect(),
                ))
            }
            camera_discovery::CameraDiscoveryState::NotFound => {
                Some(agent_bridge::CachedDiscovery::new(
                    agent_bridge::BridgeDiscoveryState::NotFound,
                    None,
                    Vec::new(),
                ))
            }
            camera_discovery::CameraDiscoveryState::Failed(message) => {
                Some(agent_bridge::CachedDiscovery::new(
                    agent_bridge::BridgeDiscoveryState::Failed,
                    Some(message.clone()),
                    Vec::new(),
                ))
            }
        };
        let (sequence, positive, negative) = self.paint_evidence.get();
        let paint = (sequence > 0).then(|| {
            let snapshot = self.supervisor.snapshot_shared();
            let frame = snapshot
                .frame
                .as_ref()
                .filter(|frame| frame.sequence == sequence)
                .cloned();
            match &frame {
                Some(frame) => agent_bridge::PaintEvidence::from_preview_frame(frame),
                None => agent_bridge::PaintEvidence::new(sequence, 0, positive, negative),
            }
        });
        bridge.set_harvest(discovery, paint);
    }

    pub(crate) fn toggle_preview(&mut self, cx: &mut Context<'_, Self>) {
        let Some(paused) = self.command_state.preview_paused() else {
            self.status = "Preview status isn't available yet. Wait for the preview to start, then try again.".into();
            cx.notify();
            return;
        };
        if self.command_state.preview_pending() {
            return;
        }
        let target = !paused;
        let command = if target {
            capture_protocol::UiCommand::PausePreview
        } else {
            capture_protocol::UiCommand::ResumePreview
        };
        match self.supervisor.command(command, String::new(), 0) {
            Ok(()) => {
                if let Err(error) = self.command_state.request_preview(target) {
                    self.status = format!("Preview command was not queued: {error}. Try again.");
                }
            }
            Err(error) => self.command_state.reject_preview(&error),
        }
        cx.notify();
    }

    pub(crate) fn toggle_telemetry_details(&mut self, cx: &mut Context<'_, Self>) {
        self.show_telemetry_details = !self.show_telemetry_details;
        cx.notify();
    }

    pub(crate) fn toggle_error_details(&mut self, cx: &mut Context<'_, Self>) {
        self.show_error_details = !self.show_error_details;
        cx.notify();
    }

    pub(crate) fn retry_camera(&mut self, cx: &mut Context<'_, Self>) {
        self.camera_discovery.reset_auto_connect_attempt();
        self.show_error_details = false;
        self.show_session_details = false;
        self.start_camera(cx);
    }

    pub(crate) fn copy_session_error_details(&self, cx: &mut App) {
        let snapshot = self.supervisor.snapshot();
        if let Some(diagnostic) =
            session_diagnostics::SessionDiagnostic::primary(&snapshot.session_errors)
        {
            cx.write_to_clipboard(ClipboardItem::new_string(diagnostic.copy_text()));
        }
    }

    pub(crate) fn sync_idle_sleep_guard(&mut self, cx: &mut Context<'_, Self>) {
        if self.command_state.recording_active() != Some(true) {
            self.idle_sleep_guard = None;
            self.idle_sleep_task = None;
            return;
        }
        if self.idle_sleep_guard.is_some() || self.idle_sleep_task.is_some() {
            return;
        }
        self.idle_sleep_task = Some(cx.spawn(async move |this, cx| {
            let task = cx.update(|cx| cx.prevent_idle_sleep("Recording in progress"));
            let guard = task.await;
            if let Err(error) = this.update(cx, |this, cx| {
                match guard {
                    Ok(guard) if this.command_state.recording_active() == Some(true) => {
                        this.idle_sleep_guard = Some(guard);
                    }
                    Ok(_) => {}
                    Err(error) => {
                        this.status = format!(
                            "Idle sleep could not be prevented during recording: {error:#}"
                        );
                    }
                }
                this.idle_sleep_task = None;
                cx.notify();
            }) {
                report_detached_ui_update("idle sleep guard update", error);
            }
        }));
    }

    pub(crate) fn start_recording(&mut self, cx: &mut Context<'_, Self>) -> Result<String, String> {
        if self.reject_during_close(cx) {
            return Err("Capture is closing.".into());
        }
        if self.supervisor.is_recording_preparation_active() {
            let message = "Recording preparation is already in progress.".to_owned();
            self.command_state.reject_recording(&message);
            self.status = message.clone();
            cx.notify();
            return Err(message);
        }
        if self.supervisor.calibrated_recording().is_active() {
            let message = "Wait for hot-pixel calibration to finish or cancel it first.".to_owned();
            self.command_state.reject_recording(&message);
            self.status = message.clone();
            cx.notify();
            return Err(message);
        }
        let snapshot = self.supervisor.snapshot();
        if let Err(error) = self.sync_command_service(&snapshot) {
            let message = error.to_string();
            self.command_state.reject_recording(&message);
            self.status = message.clone();
            cx.notify();
            return Err(message);
        }
        if !matches!(snapshot.phase, Phase::Running) || !self.command_state.recording_can_start() {
            let message = "Start the preview before recording.".to_owned();
            self.command_state.reject_recording(&message);
            self.status = message.clone();
            cx.notify();
            return Err(message);
        }
        let prefs = match try_lock_preferences(&self.preferences) {
            Ok(prefs) => prefs.clone(),
            Err(error) => {
                let message = error.to_string();
                self.command_state.reject_recording(&message);
                self.status = message.clone();
                cx.notify();
                return Err(message);
            }
        };
        let started_at = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(started_at) => started_at,
            Err(error) => {
                let message = format!(
                    "Recording was not started: the system clock is invalid ({error}). Set the clock, then try again."
                );
                self.command_state.reject_recording(&message);
                self.status = message.clone();
                cx.notify();
                return Err(message);
            }
        };
        let output = self.pending_recording_path.clone().unwrap_or_else(|| {
            recording_policy::session_stem(prefs.output_dir(), started_at).with_extension("mcap")
        });
        if output.exists() {
            let message = format!(
                "A file already exists at {}. Choose another recording name.",
                output.display()
            );
            self.command_state.reject_recording(&message);
            self.status = message.clone();
            cx.notify();
            return Err(message);
        }
        let output_path = output.display().to_string();
        let outcome = match self.source_mode.session_source() {
            Source::Camera | Source::Synthetic => {
                if let Err(error) = self.sync_bench_setup() {
                    let message = error.to_string();
                    self.command_state.reject_recording(&message);
                    self.status = message.clone();
                    cx.notify();
                    return Err(message);
                }
                let requirements = prefs.hardware_requirements();
                let bench = self.supervisor.bench_requirements();
                let plan = RecordingPreparationPlan {
                    calibrate_hot_pixels: self.source_mode.session_source() == Source::Camera
                        && requirements.calibrate_hot_pixels,
                    darken_displays: bench.darken_displays,
                    instrument_targets: bench.targets,
                    preset: bench.preset,
                };
                if plan.requires_async_preparation() {
                    self.command_state.retry_preparation();
                    let context = RecordingPreparationContext {
                        destination: output_path.clone(),
                        accumulation_ms: prefs.accumulation_ms(),
                        recording_context: snapshot.recording_context.clone(),
                    };
                    match self.supervisor.start_prepared_recording(context, plan) {
                        Ok(()) => {
                            self.pending_recording_path = None;
                            self.inline_name_edit.cancel();
                            self.output_path = output;
                            self.command_state.observe_recording_preparation(
                                &self.supervisor.recording_preparation(),
                            );
                            if self.supervisor.is_recording_preparation_active() {
                                self.status = self
                                    .recording_preparation_status()
                                    .unwrap_or_else(|| "Preparing bench instruments…".into());
                                self.arm_recording_preparation_deadline(cx);
                                self.arm_calibrated_recording_deadline(cx);
                                Ok("recording preparation started".into())
                            } else {
                                let snapshot = self.supervisor.snapshot();
                                if let Err(error) = self.sync_command_service(&snapshot) {
                                    let message = error.to_string();
                                    self.command_state.reject_recording(&message);
                                    self.status = message.clone();
                                    cx.notify();
                                    return Err(message);
                                }
                                self.command_state.complete_preparation_ready();
                                if let Err(error) =
                                    self.command_state.request_recording_start(output_path)
                                {
                                    let message = format!(
                                        "Recording command was not queued: {error}. Try again."
                                    );
                                    self.command_state.reject_recording(&message);
                                    self.status = message.clone();
                                    Err(message)
                                } else {
                                    Ok("recording start requested".into())
                                }
                            }
                        }
                        Err(error) => {
                            self.command_state.reject_recording(&error);
                            self.status = error.clone();
                            Err(error)
                        }
                    }
                } else {
                    match self
                        .supervisor
                        .start_recording(output_path.clone(), prefs.accumulation_ms())
                    {
                        Ok(()) => {
                            self.pending_recording_path = None;
                            self.inline_name_edit.cancel();
                            self.output_path = output;
                            if let Err(error) =
                                self.command_state.request_recording_start(output_path)
                            {
                                let message = format!(
                                    "Recording command was not queued: {error}. Try again."
                                );
                                self.command_state.reject_recording(&message);
                                self.status = message.clone();
                                Err(message)
                            } else {
                                Ok("recording start requested".into())
                            }
                        }
                        Err(error) => {
                            self.command_state.reject_recording(&error);
                            Err(error)
                        }
                    }
                }
            }
            Source::Replay => {
                let message = "Recording is unavailable during replay.".to_owned();
                self.command_state.reject_recording(&message);
                self.status = message.clone();
                Err(message)
            }
        };
        cx.notify();
        outcome
    }

    pub(crate) fn begin_pending_recording_name(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.close_state.borrow().blocks_actions() {
            return;
        }
        if matches!(
            self.command_state.recording_phase(),
            Some(
                capture_protocol::wire::RecordingPhase::Starting
                    | capture_protocol::wire::RecordingPhase::Recording
                    | capture_protocol::wire::RecordingPhase::Flushing
            )
        ) {
            self.status = "Stop Recording before choosing another name.".into();
            cx.notify();
            return;
        }
        let prefs = match try_lock_preferences(&self.preferences) {
            Ok(prefs) => prefs.clone(),
            Err(error) => {
                self.status = error.to_string();
                cx.notify();
                return;
            }
        };
        let suggested = match self
            .pending_recording_path
            .as_ref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
        {
            Some(name) => name,
            None => {
                let started_at = match SystemTime::now().duration_since(UNIX_EPOCH) {
                    Ok(started_at) => started_at,
                    Err(error) => {
                        self.status = format!(
                            "Couldn't suggest a recording name because the system clock is invalid ({error}). Set the clock, then try again."
                        );
                        cx.notify();
                        return;
                    }
                };
                let stem = recording_policy::session_stem(prefs.output_dir(), started_at)
                    .with_extension("mcap");
                match stem.file_name() {
                    Some(name) => name.to_string_lossy().into_owned(),
                    None => "recording.mcap".into(),
                }
            }
        };
        self.open_inline_name_edit(InlineNameTarget::NextRecording, suggested, window, cx);
    }

    pub(crate) fn begin_loaded_recording_rename(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.source_mode.session_source() != Source::Replay {
            self.status = "Open a recording before renaming it.".into();
            cx.notify();
            return;
        }
        if matches!(
            self.supervisor.snapshot().phase,
            Phase::Starting | Phase::Stopping
        ) {
            self.status = "Wait for replay to finish loading or stopping.".into();
            cx.notify();
            return;
        }
        let Some(current) = self.replay_selection.display_path().map(Path::to_path_buf) else {
            return;
        };
        let initial = inline_name_edit::display_file_name(&current);
        self.open_inline_name_edit(InlineNameTarget::LoadedRecording, initial, window, cx);
    }

    pub(crate) fn open_inline_name_edit(
        &mut self,
        target: InlineNameTarget,
        initial: String,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let input = cx.new(|cx| ContextTextInput::new(target.input_label(), initial.clone(), cx));
        input.update(cx, |input, cx| {
            input.select_range(inline_name_edit::stem_byte_range(&initial), cx)
        });
        let subscriptions = vec![
            cx.subscribe(
                &input,
                |this, _, event: &ContextTextInputEvent, cx| match event {
                    ContextTextInputEvent::Submit(text) => {
                        this.commit_inline_name(text.clone(), cx)
                    }
                    ContextTextInputEvent::Cancel => this.cancel_inline_name(cx),
                },
            ),
            cx.observe(&input, |this, input, cx| {
                if !input.read(cx).has_error() && this.inline_name_edit.error().is_some() {
                    this.inline_name_edit.clear_error();
                    cx.notify();
                }
            }),
        ];
        self.inline_name_edit = InlineNameEditState::begin(
            target,
            InlineNameSession {
                input: input.clone(),
                _subscriptions: subscriptions,
            },
        );
        window.focus(&input.focus_handle(cx), cx);
        cx.notify();
    }

    pub(crate) fn commit_inline_name(&mut self, typed: String, cx: &mut Context<'_, Self>) {
        let Some(target) = self.inline_name_edit.target() else {
            return;
        };
        let Some(input) = self
            .inline_name_edit
            .payload()
            .map(|session| session.input.clone())
        else {
            return;
        };
        match target {
            InlineNameTarget::LoadedRecording => {
                let Some(current) = self.replay_selection.display_path().map(Path::to_path_buf)
                else {
                    self.reject_inline_name(
                        &input,
                        "Open a recording before renaming it.".into(),
                        cx,
                    );
                    return;
                };
                let destination =
                    match inline_name_edit::resolve_rename_destination(&current, &typed) {
                        Ok(destination) => destination,
                        Err(error) => {
                            self.reject_inline_name(&input, error.message(), cx);
                            return;
                        }
                    };
                if inline_name_edit::same_file(&destination, &current) {
                    self.inline_name_edit.finish();
                    cx.notify();
                    return;
                }
                match self.apply_recording_rename(current, destination, cx) {
                    RecordingRenameOutcome::Applied => {
                        self.inline_name_edit.finish();
                    }
                    RecordingRenameOutcome::Rejected => {
                        let message = self.status.clone();
                        self.reject_inline_name(&input, message, cx);
                        return;
                    }
                }
            }
            InlineNameTarget::NextRecording => {
                let prefs = try_lock_preferences(&self.preferences).map(|prefs| prefs.clone());
                let prefs = match prefs {
                    Ok(prefs) => prefs,
                    Err(error) => {
                        let message = error.to_string();
                        self.reject_inline_name(&input, message, cx);
                        return;
                    }
                };
                let destination = match inline_name_edit::resolve_pending_destination(
                    prefs.output_dir(),
                    &typed,
                    self.pending_recording_path.as_deref(),
                ) {
                    Ok(destination) => destination,
                    Err(error) => {
                        self.reject_inline_name(&input, error.message(), cx);
                        return;
                    }
                };
                let name = destination
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| destination.display().to_string());
                self.pending_recording_path = Some(destination);
                self.inline_name_edit.finish();
                self.status = format!("Next recording will be saved as {name}.");
            }
        }
        cx.notify();
    }

    pub(crate) fn reject_inline_name(
        &mut self,
        input: &Entity<ContextTextInput>,
        message: String,
        cx: &mut Context<'_, Self>,
    ) {
        input.update(cx, |input, cx| input.set_error(Some(message.clone()), cx));
        self.inline_name_edit.set_error(message.clone());
        self.status = message;
        cx.notify();
    }

    pub(crate) fn cancel_inline_name(&mut self, cx: &mut Context<'_, Self>) {
        if self.inline_name_edit.cancel().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn apply_recording_rename(
        &mut self,
        current: PathBuf,
        destination: PathBuf,
        cx: &mut Context<'_, Self>,
    ) -> RecordingRenameOutcome {
        if self.replay_analysis.read(cx).export_active() {
            self.status =
                "Wait for the clip export to finish before renaming the recording.".into();
            return RecordingRenameOutcome::Rejected;
        }
        let destination = normalize_mcap_destination(destination);
        if self.replay_selection.source_kind() == Some(replay_selection::ReplaySourceKind::RawEvt3)
        {
            let Some(current) = self.replay_selection.evidence_path().map(Path::to_path_buf) else {
                self.status = "The raw recording is no longer loaded. Reopen it.".into();
                return RecordingRenameOutcome::Rejected;
            };
            let raw_destination = destination.with_extension("evt3");
            if inline_name_edit::same_file(&raw_destination, &current) {
                return RecordingRenameOutcome::Applied;
            }
            if raw_destination.exists() {
                self.status = format!(
                    "Raw evidence already exists at {}. Choose another name.",
                    raw_destination.display()
                );
                return RecordingRenameOutcome::Rejected;
            }
            let sidecar = prophesee_events::raw_evt3::checkpoint_sidecar_path(&current);
            let sidecar_destination =
                prophesee_events::raw_evt3::checkpoint_sidecar_path(&raw_destination);
            if sidecar.is_file() && sidecar_destination.exists() {
                self.status = format!(
                    "Checkpoint evidence already exists at {}. Choose another name.",
                    sidecar_destination.display()
                );
                return RecordingRenameOutcome::Rejected;
            }
            let mut errors = Vec::new();
            if let Err(error) = std::fs::rename(&current, &raw_destination) {
                errors.push(format!("raw EVT3: {error}"));
            }
            if sidecar.is_file()
                && let Err(error) = std::fs::rename(&sidecar, &sidecar_destination)
            {
                errors.push(format!("checkpoint sidecar: {error}"));
            }
            if !errors.is_empty() {
                self.status = format!(
                    "The recording was partly renamed: {}. Check both names before continuing.",
                    errors.join(". ")
                );
                return RecordingRenameOutcome::Rejected;
            }
            if let Err(error) = self
                .replay_selection
                .relocate_source(raw_destination.clone())
            {
                self.status = error.to_string();
                return RecordingRenameOutcome::Rejected;
            }
            self.output_path = raw_destination;
            if let Some(cache) = self.replay_selection.path().map(Path::to_path_buf) {
                self.replay_analysis.update(cx, |panel, cx| {
                    panel.set_native_source_path(Some(cache), cx);
                });
            }
            self.status = format!(
                "Renamed recording to {}.",
                destination
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| destination.display().to_string())
            );
            return RecordingRenameOutcome::Applied;
        }

        if inline_name_edit::same_file(&destination, &current) {
            return RecordingRenameOutcome::Applied;
        }
        if destination.exists() {
            self.status = format!(
                "A file already exists at {}. Choose another name.",
                destination.display()
            );
            return RecordingRenameOutcome::Rejected;
        }
        let raw = current.with_extension("evt3");
        let raw_destination = destination.with_extension("evt3");
        let sidecar = prophesee_events::raw_evt3::checkpoint_sidecar_path(&current);
        let sidecar_destination = prophesee_events::raw_evt3::checkpoint_sidecar_path(&destination);
        if raw.is_file() && raw_destination.exists() {
            self.status = format!(
                "Raw evidence already exists at {}. Choose another name.",
                raw_destination.display()
            );
            return RecordingRenameOutcome::Rejected;
        }
        if sidecar.is_file() && sidecar_destination.exists() {
            self.status = format!(
                "Checkpoint evidence already exists at {}. Choose another name.",
                sidecar_destination.display()
            );
            return RecordingRenameOutcome::Rejected;
        }
        let mut errors = Vec::new();
        if raw.is_file()
            && let Err(error) = std::fs::rename(&raw, &raw_destination)
        {
            errors.push(format!("raw evidence: {error}"));
        }
        if let Err(error) = std::fs::rename(&current, &destination) {
            errors.push(format!("MCAP: {error}"));
        }
        if sidecar.is_file()
            && let Err(error) = std::fs::rename(&sidecar, &sidecar_destination)
        {
            errors.push(format!("checkpoint sidecar: {error}"));
        }
        if !errors.is_empty() {
            self.status = format!(
                "The recording was partly renamed: {}. Check both names before continuing.",
                errors.join(". ")
            );
            return RecordingRenameOutcome::Rejected;
        }
        match replay_selection::ReplayRequest::validate(destination.clone()) {
            Ok(request) => {
                self.replay_selection.load(request);
                self.output_path = destination.clone();
                self.replay_analysis.update(cx, |panel, cx| {
                    panel.relocate_source(destination.clone(), cx);
                });
                self.status = format!(
                    "Renamed recording to {}.",
                    destination
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| destination.display().to_string())
                );
                RecordingRenameOutcome::Applied
            }
            Err(error) => {
                self.status = format!("The recording was renamed but is not a valid MCAP: {error}");
                RecordingRenameOutcome::Rejected
            }
        }
    }

    pub(crate) fn start_calibration(&mut self, cx: &mut Context<'_, Self>) {
        if self.reject_during_close(cx) {
            return;
        }
        if !matches!(self.supervisor.snapshot().phase, Phase::Running)
            || !self.command_state.recording_can_start()
        {
            self.status = "Start the camera preview before calibrating.".into();
            cx.notify();
            return;
        }
        let prefs = match try_lock_preferences(&self.preferences) {
            Ok(prefs) => prefs.clone(),
            Err(error) => {
                self.status = error.to_string();
                cx.notify();
                return;
            }
        };
        let started_at = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(started_at) => started_at,
            Err(error) => {
                self.status = format!(
                    "Calibration was not started: the system clock is invalid ({error}). Set the clock, then try again."
                );
                cx.notify();
                return;
            }
        };
        let destination = self.pending_recording_path.clone().unwrap_or_else(|| {
            recording_policy::session_stem(prefs.output_dir(), started_at).with_extension("mcap")
        });
        if destination.exists() {
            self.status = format!(
                "A file already exists at {}. Choose another recording name.",
                destination.display()
            );
            cx.notify();
            return;
        }
        match self.supervisor.start_calibrated_recording(
            destination.display().to_string(),
            prefs.accumulation_ms(),
            HotPixelMaskSelection::Detected,
            true,
            false,
        ) {
            Ok(()) => {
                self.pending_recording_path = None;
                self.inline_name_edit.cancel();
                self.status = "Measuring hot pixels…".into();
                self.arm_calibrated_recording_deadline(cx);
            }
            Err(error) => {
                self.status = format!("Calibration was not started: {error}");
            }
        }
        cx.notify();
    }

    pub(crate) fn calibrated_recording_status(&self) -> Option<String> {
        let state = self.supervisor.calibrated_recording();
        match state.stage() {
            CalibratedRecordingStage::Idle => None,
            CalibratedRecordingStage::Baseline
            | CalibratedRecordingStage::Apply
            | CalibratedRecordingStage::Reopen
            | CalibratedRecordingStage::Verification
            | CalibratedRecordingStage::RecordingStart => Some(format!(
                "Calibrating hot pixels: {} in progress. Recording stays off until it finishes or is cancelled.",
                state.stage().label()
            )),
            CalibratedRecordingStage::Completed => {
                Some(if state.plan().is_some_and(|plan| plan.start_recording) {
                    "Hot-pixel mask applied and verified. Recording start submitted.".into()
                } else {
                    "Hot-pixel mask applied and verified. Recording is ready.".into()
                })
            }
            CalibratedRecordingStage::Failed => state
                .failure()
                .map(process_supervisor::CalibratedRecordingFailure::copy)
                .or_else(|| Some("Hot-pixel calibration failed.".into())),
            CalibratedRecordingStage::Cancelled => state
                .cancellation()
                .map(process_supervisor::CalibratedRecordingCancellation::copy)
                .or_else(|| Some("Hot-pixel calibration was cancelled.".into())),
        }
    }

    pub(crate) fn advance_calibrated_recording(&mut self, cx: &mut Context<'_, Self>) {
        let before = self.supervisor.calibrated_recording();
        if before.is_active() {
            let advance = self.supervisor.advance_calibrated_recording();
            let after = self.supervisor.calibrated_recording();
            self.arm_calibrated_recording_deadline(cx);
            if before.stage() != after.stage() {
                self.status = self
                    .calibrated_recording_status()
                    .unwrap_or_else(|| "Calibrating hot pixels…".into());
                cx.notify();
            }
            if let CalibratedRecordingAdvance::Failed(failure) = &advance {
                self.status = failure.copy();
                cx.notify();
            }
            if matches!(advance, CalibratedRecordingAdvance::Completed) {
                self.status = self
                    .calibrated_recording_status()
                    .unwrap_or_else(|| "Hot-pixel calibration completed.".into());
                cx.notify();
            }
        } else {
            self.arm_calibrated_recording_deadline(cx);
        }
    }

    pub(crate) fn arm_calibrated_recording_deadline(&mut self, cx: &mut Context<'_, Self>) {
        let state = self.supervisor.calibrated_recording();
        let Some((generation, remaining)) = state.baseline_deadline() else {
            self.calibrated_recording_deadline = None;
            self.calibrated_recording_deadline_generation = None;
            return;
        };
        if self.calibrated_recording_deadline_generation == Some(generation) {
            return;
        }
        self.calibrated_recording_deadline_generation = Some(generation);
        self.calibrated_recording_deadline = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(remaining.max(Duration::from_millis(10)))
                .await;
            if let Err(error) = this.update(cx, |view, cx| {
                if view.supervisor.is_recording_preparation_active() {
                    view.advance_recording_preparation(cx);
                } else {
                    view.advance_calibrated_recording(cx);
                }
            }) {
                report_detached_ui_update("calibrated recording deadline update", error);
            }
        }));
    }

    pub(crate) fn recording_preparation_status(&self) -> Option<String> {
        let state = self.supervisor.recording_preparation();
        match &state {
            RecordingPreparationSnapshot::Idle => None,
            RecordingPreparationSnapshot::CalibratingHotPixels { .. } => Some(format!(
                "Preparing recording: {} before arming bench instruments…",
                state.stage().label().to_lowercase()
            )),
            RecordingPreparationSnapshot::DarkeningDisplays { .. } => Some(format!(
                "Preparing recording: {} before arming wavegen…",
                state.stage().label().to_lowercase()
            )),
            RecordingPreparationSnapshot::ArmingBench { preset_summary, .. } => Some(format!(
                "Preparing recording: {} ({preset_summary})…",
                state.stage().label().to_lowercase()
            )),
            RecordingPreparationSnapshot::Failed { .. }
            | RecordingPreparationSnapshot::Cancelled { .. } => state.message().map(str::to_owned),
        }
    }

    pub(crate) fn bench_setup_status(&self) -> Result<Option<String>, UiStateLockError> {
        let (auto_setup_bench, requirements) =
            with_preferences(&self.preferences, |preferences| {
                (
                    preferences.auto_setup_bench(),
                    preferences.hardware_requirements(),
                )
            })?;
        let bench = self.effective_bench_requirements();
        if !auto_setup_bench && !bench.active() {
            return Ok(None);
        }
        if !bench.active() {
            return Ok(Some("Bench instruments: wavegen off, scope off.".into()));
        }
        let targets = bench.targets;
        let preset = requirements.bench.preset;
        let bench_state = cached_bench_state(&self.supervisor);
        let wavegen_text = if targets.includes_wavegen() {
            instrument_setup_token(&bench_state.wavegen_setup)
        } else {
            "off".to_owned()
        };
        let scope_text = if targets.includes_scope() {
            scope_setup_token(&bench_state.scope_setup)
        } else {
            "off".to_owned()
        };
        Ok(Some(format!(
            "Bench setup: wavegen {wavegen_text}, scope {scope_text}. Wavegen {}. Scope {}.",
            ensure_sentence_period(&preset.wavegen.summary()),
            ensure_sentence_period(&preset.scope.summary())
        )))
    }

    pub(crate) fn advance_recording_preparation(&mut self, cx: &mut Context<'_, Self>) -> bool {
        let before = self.supervisor.recording_preparation();
        self.command_state.observe_recording_preparation(&before);
        let prepared_destination = match &before {
            RecordingPreparationSnapshot::CalibratingHotPixels { destination }
            | RecordingPreparationSnapshot::DarkeningDisplays { destination }
            | RecordingPreparationSnapshot::ArmingBench { destination, .. } => {
                Some(destination.clone())
            }
            RecordingPreparationSnapshot::Idle
            | RecordingPreparationSnapshot::Failed { .. }
            | RecordingPreparationSnapshot::Cancelled { .. } => None,
        };
        if before.is_active() {
            let after = self.supervisor.advance_recording_preparation();
            self.command_state.observe_recording_preparation(&after);
            self.arm_recording_preparation_deadline(cx);
            self.arm_calibrated_recording_deadline(cx);
            if before != after {
                match &after {
                    RecordingPreparationSnapshot::Idle => {
                        if let Some(destination) = prepared_destination {
                            let snapshot = self.supervisor.snapshot();
                            if let Err(error) = self.sync_command_service(&snapshot) {
                                self.status = error.to_string();
                                cx.notify();
                                return true;
                            }
                            self.command_state.complete_preparation_ready();
                            if let Err(error) =
                                self.command_state.request_recording_start(destination)
                            {
                                self.status = format!(
                                    "Recording command was not queued: {error}. Try again."
                                );
                            } else {
                                self.status =
                                    "Bench setup verified. Recording start submitted.".into();
                            }
                        } else {
                            self.status = "Bench setup verified. Recording start submitted.".into();
                        }
                    }
                    RecordingPreparationSnapshot::Failed { message, .. } => {
                        self.command_state.reject_recording(message);
                        self.status = message.clone();
                    }
                    RecordingPreparationSnapshot::Cancelled { message, .. } => {
                        self.status = message.clone();
                    }
                    RecordingPreparationSnapshot::CalibratingHotPixels { .. }
                    | RecordingPreparationSnapshot::DarkeningDisplays { .. }
                    | RecordingPreparationSnapshot::ArmingBench { .. } => {
                        if let Some(status) = self.recording_preparation_status() {
                            self.status = status;
                        }
                    }
                }
                cx.notify();
                return true;
            }
            false
        } else {
            self.arm_recording_preparation_deadline(cx);
            false
        }
    }

    pub(crate) fn arm_recording_preparation_deadline(&mut self, cx: &mut Context<'_, Self>) {
        let Some(deadline) = self.supervisor.recording_preparation_deadline() else {
            self.recording_preparation_deadline = None;
            return;
        };
        if self
            .recording_preparation_deadline
            .as_ref()
            .is_some_and(|active| active.target == deadline)
        {
            return;
        }
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(10));
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(remaining).await;
            if let Err(error) = this.update(cx, |view, cx| {
                view.advance_recording_preparation(cx);
            }) {
                report_detached_ui_update("recording preparation deadline update", error);
            }
        });
        self.recording_preparation_deadline = Some(RecordingPreparationDeadline {
            target: deadline,
            _task: task,
        });
    }

    pub(crate) fn cancel_recording_preparation(&mut self, cx: &mut Context<'_, Self>) {
        match self.supervisor.cancel_recording_preparation() {
            Ok(()) => {
                self.command_state
                    .observe_recording_preparation(&self.supervisor.recording_preparation());
                self.recording_preparation_deadline = None;
                self.calibrated_recording_deadline = None;
                self.calibrated_recording_deadline_generation = None;
                self.status = "Recording preparation cancelled.".into();
            }
            Err(error) => {
                self.status = format!("No recording preparation is active: {error}");
            }
        }
        cx.notify();
    }

    pub(crate) fn cancel_calibrated_recording(&mut self, cx: &mut Context<'_, Self>) {
        match self
            .supervisor
            .cancel_calibrated_recording(CalibratedRecordingCancellationReason::OperatorRequested)
        {
            Some(cancellation) => {
                self.status = cancellation.copy();
                self.calibrated_recording_deadline = None;
                self.calibrated_recording_deadline_generation = None;
            }
            None => self.status = "No hot-pixel calibration is active.".into(),
        }
        cx.notify();
    }

    pub(crate) fn stop_recording(&mut self, cx: &mut Context<'_, Self>) {
        let snapshot = self.supervisor.snapshot();
        if let Err(error) = self.sync_command_service(&snapshot) {
            self.status = error.to_string();
            cx.notify();
            return;
        }
        if self.command_state.recording_phase()
            != Some(capture_protocol::wire::RecordingPhase::Recording)
            || self.command_state.recording_pending()
        {
            return;
        }
        let Some(path) = self.command_state.recording_path().map(str::to_owned) else {
            self.command_state
                .reject_recording("current recording path is unavailable");
            cx.notify();
            return;
        };
        match self
            .supervisor
            .command(capture_protocol::UiCommand::StopRecording, String::new(), 0)
        {
            Ok(()) => {
                if let Err(error) = self.command_state.request_recording_stop(path) {
                    self.status = format!("Recording command was not queued: {error}. Try again.");
                }
            }
            Err(error) => self.command_state.reject_recording(&error),
        }
        cx.notify();
    }

    pub(crate) fn toggle_rerun(&mut self, cx: &mut Context<'_, Self>) {
        if self.reject_during_close(cx) {
            return;
        }
        let Some((command, target)) = self.command_state.rerun_command_target() else {
            return;
        };
        match self.supervisor.command(command, String::new(), 0) {
            Ok(()) => {
                if let Err(error) = self.command_state.request_rerun(target) {
                    self.status = format!("Rerun command was not queued: {error}. Try again.");
                }
            }
            Err(error) => self.command_state.reject_rerun(&error),
        }
        cx.notify();
    }

    pub(crate) fn select_source(&mut self, source: Source, cx: &mut Context<'_, Self>) {
        if self.reject_during_close(cx) {
            return;
        }
        if self.command_state.recording_active() == Some(true) {
            self.status = "Stop Recording before switching sources.".into();
            cx.notify();
            return;
        }
        let previous_session_source = self.source_mode.session_source();
        self.source_mode.select(source);
        if source != Source::Replay
            && self
                .inline_name_edit
                .is_editing(InlineNameTarget::LoadedRecording)
        {
            self.inline_name_edit.cancel();
        }
        self.replay_selection_generation = self.replay_selection_generation.wrapping_add(1);
        self.reset_preview_view();
        if supervisor_is_active(&self.supervisor) && source != previous_session_source {
            self.status = if source == Source::Replay {
                "Stopping the active session to choose a recording…".into()
            } else {
                self.pending_launch = Some(PendingLaunch::Source(source));
                "Stopping the active session to switch sources…".into()
            };
            self.supervisor.stop();
        }
        cx.notify();
    }

    pub(crate) fn activate_primary(&mut self, cx: &mut Context<'_, Self>) {
        let snapshot = self.supervisor.snapshot_shared();
        let source = self.source_mode.action_source(snapshot.phase.is_active());
        let context = if source == Source::Replay {
            ui_design::ShellContext::Replay {
                stage: ui_design::ReplayStage::from_phase(&snapshot.phase),
                loaded: self.replay_selection.is_loaded(),
                looping: self.replay_selection.looping(),
                closing: self.close_state.borrow().blocks_actions(),
                has_image: false,
            }
        } else {
            ui_design::ShellContext::Live {
                source,
                phase: snapshot.phase.clone(),
                has_image: false,
                closing: self.close_state.borrow().blocks_actions(),
                recording_active: self.command_state.recording_active() == Some(true),
            }
        };
        let actions = ui_design::ShellActions::from_context(&context);
        match actions.primary_action {
            ui_design::PrimaryAction::StopReplay | ui_design::PrimaryAction::StopPreview => {
                self.stop(cx)
            }
            ui_design::PrimaryAction::StoppingReplay
            | ui_design::PrimaryAction::StoppingPreview => {}
            ui_design::PrimaryAction::ReplayRecording => self.replay_from_start(cx),
            ui_design::PrimaryAction::OpenRecording => self.open_recording(cx),
            ui_design::PrimaryAction::StartCamera => self.start_camera(cx),
            ui_design::PrimaryAction::StartSynthetic => self.start_demo(cx),
        }
    }

    pub(crate) fn replay_from_start(&mut self, cx: &mut Context<'_, Self>) {
        if self.reject_during_close(cx) {
            return;
        }
        if supervisor_is_active(&self.supervisor) {
            return;
        }
        let Some(request) = self.replay_selection.restart_request() else {
            self.status = "Open a recording.".into();
            cx.notify();
            return;
        };
        let (in_point, out_point) = self.replay_analysis.read(cx).playback_draft();
        if let Ok(selection) =
            replay_selection::PlaybackSelection::from_endpoints(in_point, out_point)
        {
            self.replay_selection.set_playback_selection(selection);
        }
        self.begin_validated(Source::Replay, Some(request), cx);
    }

    pub(crate) fn toggle_replay_loop(&mut self, cx: &mut Context<'_, Self>) {
        if !self.replay_selection.is_loaded() || self.close_state.borrow().blocks_actions() {
            return;
        }
        let phase = self.supervisor.snapshot().phase;
        if matches!(phase, Phase::Error | Phase::Stopping) {
            cx.notify();
            return;
        }
        let (in_point, out_point) = self.replay_analysis.read(cx).playback_draft();
        if let Ok(selection) =
            replay_selection::PlaybackSelection::from_endpoints(in_point, out_point)
        {
            self.replay_selection.set_playback_selection(selection);
        }
        self.replay_selection.toggle_looping();
        let looping = self.replay_selection.looping();
        if matches!(phase, Phase::Running) {
            self.replay_analysis.update(cx, |panel, cx| {
                panel.request_playback_loop(looping, cx);
            });
        }
        cx.notify();
    }

    pub(crate) fn start_demo(&mut self, cx: &mut Context<'_, Self>) {
        self.begin(Source::Synthetic, None, cx);
    }

    fn launch_camera(&mut self, cx: &mut Context<'_, Self>) {
        self.begin(Source::Camera, None, cx);
    }

    pub(crate) fn start_camera(&mut self, cx: &mut Context<'_, Self>) {
        if supervisor_is_active(&self.supervisor) {
            return;
        }
        let detected_identity = {
            let supported = self.camera_discovery.state().supported_cameras();
            match supported.as_slice() {
                [camera] => Some(camera.identity()),
                _ => None,
            }
        };
        if let Some(identity) = detected_identity {
            self.camera_discovery.mark_active_identity(identity);
        }
        self.launch_camera(cx);
    }

    pub(crate) fn receive_replay_drop(
        &mut self,
        paths: &ExternalPaths,
        cx: &mut Context<'_, Self>,
    ) {
        if self.reject_during_close(cx) {
            return;
        }
        if self.command_state.recording_active() == Some(true) {
            self.status = "Stop Recording before replaying another file.".into();
            cx.notify();
            return;
        }
        let paths = paths.paths().to_vec();
        let is_raw_evt3 = match paths.as_slice() {
            [path] => replay_selection::is_raw_evt3(path),
            _ => false,
        };
        self.status = if is_raw_evt3 {
            "Opening raw EVT3 recording…".into()
        } else {
            "Opening the recording…".into()
        };
        self.select_replay(cx, move || {
            Ok(
                match replay_selection::ReplayRequest::from_external_paths(&paths) {
                    Ok(request) => replay_selection::PickerOutcome::Selected(request),
                    Err(error) => replay_selection::PickerOutcome::Rejected(error),
                },
            )
        });
    }

    pub(crate) fn finish_replay_selection(
        &mut self,
        generation: u64,
        result: Result<replay_selection::PickerOutcome, String>,
        cx: &mut Context<'_, Self>,
    ) {
        if generation != self.replay_selection_generation
            || self.close_state.borrow().blocks_actions()
        {
            return;
        }
        match result {
            Ok(replay_selection::PickerOutcome::Selected(request)) => {
                self.begin_validated(Source::Replay, Some(request), cx)
            }
            Ok(replay_selection::PickerOutcome::Cancelled) => {
                self.status = if supervisor_is_active(&self.supervisor) {
                    "No recording opened. The current replay continues.".into()
                } else {
                    "No recording opened.".into()
                };
            }
            Ok(replay_selection::PickerOutcome::Rejected(error)) => self.status = error.to_string(),
            Err(error) => {
                self.status = format!("Couldn't open that recording. {error} Choose another file.");
            }
        }
        cx.notify();
    }

    pub(crate) fn select_replay(
        &mut self,
        cx: &mut Context<'_, Self>,
        operation: impl FnOnce() -> Result<replay_selection::PickerOutcome, String> + Send + 'static,
    ) {
        self.replay_selection_generation = self.replay_selection_generation.wrapping_add(1);
        let generation = self.replay_selection_generation;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { operation() })
                .await;
            if let Err(error) = this.update(cx, |this, cx| {
                this.finish_replay_selection(generation, result, cx)
            }) {
                report_detached_ui_update("replay selection update", error);
            }
        })
        .detach();
    }

    pub(crate) fn open_recording(&mut self, cx: &mut Context<'_, Self>) {
        if self.reject_during_close(cx) {
            return;
        }
        if self.command_state.recording_active() == Some(true) {
            self.status = "Stop Recording before opening another file.".into();
            cx.notify();
            return;
        }
        self.replay_selection_generation = self.replay_selection_generation.wrapping_add(1);
        let generation = self.replay_selection_generation;
        self.status = "Opening recording…".into();
        let selected = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open Recording".into()),
        });
        cx.spawn(async move |this, cx| {
            let selection = selected.await;
            if let Ok(Ok(Some(paths))) = &selection
                && let [path] = paths.as_slice()
                && replay_selection::is_raw_evt3(path)
                && let Err(error) = this.update(cx, |this, cx| {
                    this.status = "Opening raw EVT3 recording…".into();
                    cx.notify();
                })
            {
                report_detached_ui_update("raw EVT3 opening status update", error);
            }
            let result = cx
                .background_executor()
                .spawn(async move {
                    match selection {
                        Ok(Ok(paths)) => Ok(replay_selection::classify_prompt_selection(paths)),
                        Ok(Err(error)) => Err(error.to_string()),
                        Err(error) => Err(format!("The file picker closed: {error}")),
                    }
                })
                .await;
            if let Err(error) = this.update(cx, |this, cx| {
                this.finish_replay_selection(generation, result, cx)
            }) {
                report_detached_ui_update("open recording selection update", error);
            }
        })
        .detach();
        cx.notify();
    }

    fn command_service_hardware_observation(
        &self,
        snapshot: &Snapshot,
    ) -> app_service_core::HardwareObservation {
        use app_service_core::{HardwareObservation, HardwarePresence};
        use native_instruments::{InstrumentDisplayState, InstrumentSetupState};
        let camera = if snapshot.source == Some(Source::Camera) && snapshot.camera_ready {
            HardwarePresence::Available
        } else {
            match self.camera_discovery.state() {
                camera_discovery::CameraDiscoveryState::Detected(_) => {
                    match self.camera_discovery.state().supported_count() {
                        0 => HardwarePresence::Absent,
                        1 => HardwarePresence::Available,
                        _ => HardwarePresence::Ambiguous,
                    }
                }
                camera_discovery::CameraDiscoveryState::NotFound => HardwarePresence::Absent,
                camera_discovery::CameraDiscoveryState::Unknown
                | camera_discovery::CameraDiscoveryState::Searching
                | camera_discovery::CameraDiscoveryState::Failed(_) => HardwarePresence::Unknown,
            }
        };
        let bench = cached_bench_state(&self.supervisor);
        let wavegen = match &bench.wavegen_setup {
            InstrumentSetupState::Staged { .. } | InstrumentSetupState::Armed { .. } => {
                HardwarePresence::Available
            }
            InstrumentSetupState::Unreachable | InstrumentSetupState::Failed { .. } => {
                HardwarePresence::Absent
            }
            InstrumentSetupState::Idle => HardwarePresence::Unknown,
        };
        let scope = match &bench.scope_setup {
            InstrumentSetupState::Staged { .. } | InstrumentSetupState::Armed { .. } => {
                HardwarePresence::Available
            }
            InstrumentSetupState::Unreachable | InstrumentSetupState::Failed { .. } => {
                HardwarePresence::Absent
            }
            InstrumentSetupState::Idle => HardwarePresence::Unknown,
        };
        let display = match (&bench.wavegen_display, &bench.scope_display) {
            (InstrumentDisplayState::Unreachable | InstrumentDisplayState::Failed { .. }, _)
            | (_, InstrumentDisplayState::Unreachable | InstrumentDisplayState::Failed { .. }) => {
                HardwarePresence::Absent
            }
            (
                InstrumentDisplayState::DarkConfirmed | InstrumentDisplayState::BlankedConfirmed,
                _,
            )
            | (
                _,
                InstrumentDisplayState::DarkConfirmed | InstrumentDisplayState::BlankedConfirmed,
            ) => HardwarePresence::Available,
            (InstrumentDisplayState::Unknown, InstrumentDisplayState::Unknown) => {
                HardwarePresence::Unknown
            }
        };
        HardwareObservation {
            camera,
            piezo: HardwarePresence::Unknown,
            oscilloscope: scope,
            waveform_generator: wavegen,
            display,
        }
    }

    pub(crate) fn sync_command_service(
        &mut self,
        snapshot: &Snapshot,
    ) -> Result<(), UiStateLockError> {
        let preferences = try_lock_preferences(&self.preferences)?.clone();
        self.command_state.sync_preferences(&preferences);
        let source = snapshot
            .source
            .unwrap_or_else(|| self.source_mode.session_source());
        self.command_state.observe_source(match source {
            Source::Camera => app_service_core::ServiceSource::Camera,
            Source::Synthetic => app_service_core::ServiceSource::Synthetic,
            Source::Replay => app_service_core::ServiceSource::Replay,
        });
        let hardware = self.command_service_hardware_observation(snapshot);
        self.command_state.observe_hardware(hardware);
        let destination = self.pending_recording_path.clone().or_else(|| {
            if self.output_path.as_os_str().is_empty() {
                None
            } else {
                Some(self.output_path.clone())
            }
        });
        self.command_state
            .observe_destination(destination.map(|path| path.display().to_string()));
        self.command_state
            .observe_recording_preparation(&self.supervisor.recording_preparation());
        Ok(())
    }

    pub(crate) fn sync_replay_panel(&mut self, snapshot: &Snapshot, cx: &mut Context<'_, Self>) {
        if let Err(error) = self.sync_command_service(snapshot) {
            self.status = error.to_string();
            cx.notify();
            return;
        }
        let (export_directory, playback_shortcuts, developer_mode) =
            match try_lock_preferences(&self.preferences) {
                Ok(settings) => (
                    settings.output_dir().to_path_buf(),
                    settings.playback_shortcuts().clone(),
                    settings.developer_mode(),
                ),
                Err(error) => {
                    self.status = format!("Replay export destination cannot be updated: {error}");
                    cx.notify();
                    return;
                }
            };
        let session_source = self.source_mode.session_source();
        let host = replay_analysis_ui::ReplayHostContext {
            source: session_source,
            live_session_active: session_source != Source::Replay
                && matches!(
                    snapshot.phase,
                    Phase::Starting | Phase::Running | Phase::Stopping
                ),
            live_recording_active: self.command_state.recording_active() == Some(true),
            recording_active: self.command_state.recording_active() != Some(false),
            replay_session_active: session_source == Source::Replay
                && matches!(snapshot.phase, Phase::Starting | Phase::Running),
            replay_completed: session_source == Source::Replay
                && snapshot.phase == Phase::Completed,
            source_generation: snapshot
                .replay_analysis_ready
                .as_ref()
                .map(|ready| ready.generation.0),
            replay_analysis_error: replay_analysis_failure(session_source, snapshot),
            export_directory,
        };
        let panel = self.replay_analysis.clone();
        let supervisor = self.supervisor.clone();
        let replay_path = self.replay_selection.path().map(Path::to_path_buf);
        let desired_looping = self.replay_selection.looping();
        let authoritative_looping = panel.update(cx, |panel, cx| {
            panel.set_supervisor(supervisor.clone());
            panel.set_developer_mode(developer_mode, cx);
            panel.set_playback_shortcuts(playback_shortcuts, cx);
            panel.set_native_source_path(replay_path.clone(), cx);
            panel.set_host_context(host, cx);
            if let Some(ready) = snapshot.replay_analysis_ready.as_ref()
                && panel.connected_generation() != Some(ready.generation)
            {
                let accepted = panel.accept_timeline_for_source(
                    ready.generation.0,
                    ready.generation,
                    ready.snapshot.clone(),
                    cx,
                );
                if accepted.is_ok_and(|accepted| accepted)
                    && ready.snapshot.timeline.playback_loop != desired_looping
                {
                    panel.request_playback_loop(desired_looping, cx);
                }
            }
            for event in supervisor.take_replay_analysis_events() {
                match event {
                    process_supervisor::ReplayAnalysisEvent::Progress(progress) => {
                        panel.receive_progress(progress, cx);
                    }
                    process_supervisor::ReplayAnalysisEvent::Result(result) => {
                        panel.receive_result_with_preview(
                            *result,
                            snapshot.frame.as_ref().map(|frame| frame.sequence),
                            cx,
                        );
                    }
                }
            }
            panel.dispatch_requests(&supervisor, cx);
            panel.effective_playback_loop()
        });
        if let Some(looping) = authoritative_looping {
            self.replay_selection.set_looping(looping);
        }
    }

    pub(crate) fn reject_during_close(&mut self, cx: &mut Context<'_, Self>) -> bool {
        if !self.close_state.borrow().blocks_actions() {
            return false;
        }
        self.status = "Closing the session. Wait for cleanup to finish.".into();
        cx.notify();
        true
    }

    pub(crate) fn start_pending_launch(&mut self, cx: &mut Context<'_, Self>) {
        if supervisor_is_active(&self.supervisor) || self.close_state.borrow().blocks_actions() {
            return;
        }
        match self.pending_launch.take() {
            Some(PendingLaunch::Replay(request)) => {
                self.begin_validated(Source::Replay, Some(request), cx);
            }
            Some(PendingLaunch::Source(source)) => {
                self.begin_validated(source, None, cx);
            }
            Some(PendingLaunch::ConnectCamera) => {
                self.request_camera_discovery(CameraDiscoveryOrigin::Manual, cx);
            }
            None => {}
        }
    }

    pub(crate) fn handle_replay_completion(&mut self, snapshot: &Snapshot) {
        let CaptureSourceMode::Replay { completion, .. } = &mut self.source_mode else {
            return;
        };
        if snapshot.phase == Phase::Error {
            *completion = ReplayCompletionNotice::Pending;
            return;
        }
        if snapshot.phase != Phase::Completed || *completion == ReplayCompletionNotice::Announced {
            return;
        }
        *completion = ReplayCompletionNotice::Announced;
        if self.close_state.borrow().blocks_actions() {
            return;
        }
        self.status =
            replay_completion_status(replay_completion(snapshot.completion_reason)).into();
    }

    pub(crate) fn begin(
        &mut self,
        source: Source,
        input: Option<PathBuf>,
        cx: &mut Context<'_, Self>,
    ) {
        let replay = match (source, input) {
            (Source::Replay, Some(path)) => {
                self.receive_replay_drop(&ExternalPaths(vec![path].into()), cx);
                return;
            }
            (Source::Replay, None) => {
                self.status =
                    "Replay requires a validated MCAP recording or raw EVT3 evidence.".into();
                cx.notify();
                return;
            }
            (_, Some(_)) => {
                self.status = "A replay file cannot be used for a live capture source.".into();
                cx.notify();
                return;
            }
            (_, None) => None,
        };
        self.begin_validated(source, replay, cx);
    }

    pub(crate) fn begin_validated(
        &mut self,
        source: Source,
        replay: Option<replay_selection::ReplayRequest>,
        cx: &mut Context<'_, Self>,
    ) {
        if self.reject_during_close(cx) {
            return;
        }
        self.reset_preview_view();
        if self.command_state.recording_active() == Some(true) {
            self.status =
                "An active capture or recording must stop before changing sources.".into();
            cx.notify();
            return;
        }
        if supervisor_is_active(&self.supervisor) {
            let pending = match replay {
                Some(request) => PendingLaunch::Replay(request),
                None if source == Source::Camera => PendingLaunch::ConnectCamera,
                None => {
                    self.status =
                        "An active capture or recording must stop before changing sources.".into();
                    cx.notify();
                    return;
                }
            };
            self.pending_launch = Some(pending);
            self.supervisor.stop();
            self.status = "Stopping the active session to switch sources…".into();
            cx.notify();
            return;
        }
        self.replay_selection_generation = self.replay_selection_generation.wrapping_add(1);
        self.source_mode.arm_replay_completion();
        self.dismissed_notifications.clear();
        let replay_path = match (source, replay) {
            (Source::Replay, Some(request)) => {
                let path = request.path().to_path_buf();
                self.replay_selection.load(request);
                self.source_mode.begin_session(Source::Replay);
                Some(path)
            }
            (Source::Replay, None) => {
                self.status =
                    "Replay requires a validated MCAP recording or raw EVT3 evidence.".into();
                cx.notify();
                return;
            }
            (_, Some(_)) => {
                self.status = "A replay file cannot be used for a live capture source.".into();
                cx.notify();
                return;
            }
            (_, None) => None,
        };
        let looping = self.replay_selection.looping();
        let playback = if looping {
            self.replay_selection.playback_selection()
        } else {
            replay_selection::PlaybackSelection::Empty
        };
        let stamp = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(stamp) => stamp,
            Err(error) => {
                self.status = format!(
                    "Capture was not started: the system clock is invalid ({error}). Set the clock, then try again."
                );
                cx.notify();
                return;
            }
        };
        let prefs = match try_lock_preferences(&self.preferences) {
            Ok(prefs) => prefs.clone(),
            Err(error) => {
                self.status = error.to_string();
                cx.notify();
                return;
            }
        };
        let output = if source != Source::Replay {
            recording_policy::session_stem(prefs.output_dir(), stamp).with_extension("mcap")
        } else {
            PathBuf::new()
        };
        let mut args = Vec::new();
        let display = display_capabilities::main_display();
        match source {
            Source::Camera => args.extend([
                "camera".into(),
                "--accumulation-ms".into(),
                prefs.accumulation_ms().to_string(),
                "--preview-fps".into(),
                display.max_fps.to_string(),
            ]),
            Source::Synthetic => args.extend([
                "synthetic".into(),
                "--accumulation-ms".into(),
                prefs.accumulation_ms().to_string(),
                "--preview-fps".into(),
                display.max_fps.to_string(),
            ]),
            Source::Replay => {
                let Some(path) = replay_path.as_ref() else {
                    self.status =
                        "Replay requires a validated MCAP recording or raw EVT3 evidence.".into();
                    cx.notify();
                    return;
                };
                args.extend(replay_worker_arguments(
                    path,
                    prefs.accumulation_ms(),
                    display.max_fps,
                    playback,
                    looping,
                ));
            }
        }
        let launch = Launch {
            program: backend_paths::program_for(source),
            args,
            output: PathBuf::new(),
            telemetry: true,
        };
        match self.supervisor.start_source(launch, Some(source)) {
            Ok(()) => {
                if source == Source::Replay
                    && let Some(path) = replay_path.as_ref()
                {
                    cx.add_recent_document(path);
                }
                self.command_state.begin_source(source);
                self.output_path = output;
                self.source_mode.begin_session(source);
                self.status = if source == Source::Replay {
                    format!(
                        "Replaying {}",
                        replay_path.as_ref().map_or_else(
                            || "unavailable".to_owned(),
                            |path| path.display().to_string(),
                        )
                    )
                } else {
                    format!("Starting {} preview. No recording file.", source.label())
                };
            }
            Err(error) => {
                self.status = format!("Could not start {}: {error}. Try again.", source.label())
            }
        }
        cx.notify();
    }

    pub(crate) fn stop(&mut self, cx: &mut Context<'_, Self>) {
        if matches!(
            self.supervisor.snapshot().phase,
            Phase::Starting | Phase::Running
        ) {
            self.supervisor.stop();
            self.status = if self.source_mode.session_source() == Source::Replay {
                "Stopping replay…".into()
            } else {
                "Stopping and flushing output…".into()
            };
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        NeedleMeasurementPump, PiezoViewState, Supervisor, cached_bench_state,
        classify_camera_connect_failure, pump_needle_measurement, store_cached_bench_state,
    };
    use crate::camera_discovery::AutoConnectFailureClass;
    use crate::process_supervisor::Snapshot;
    use crate::session_diagnostics::{DiagnosticKind, SessionDiagnostic};
    use native_instruments::{
        BenchInstrumentTargets, BenchInstrumentsUpdate, InstrumentSetupState, LvdtReading,
        ScopeChannel,
    };
    use std::time::Duration;

    fn measured(measured_unix_ms: u64) -> LvdtReading {
        LvdtReading::Measured {
            mean_voltage_v: 0.1,
            peak_to_peak_voltage_v: Some(0.2),
            measured_unix_ms,
        }
    }

    #[test]
    fn needle_measurement_pump_requests_only_for_explicit_trigger_changes() {
        let piezo = PiezoViewState::default();
        let needle = piezo.needle.clone();
        let mut needle = needle.borrow_mut();
        let mut pump = NeedleMeasurementPump::default();
        let mut requests = Vec::new();
        let mut bench = BenchInstrumentsUpdate {
            scope_setup: InstrumentSetupState::Staged {
                applied_unix_ms: 10,
            },
            updated_unix_ms: 10,
            ..Default::default()
        };
        assert!(pump_needle_measurement(
            &mut needle,
            &bench,
            None,
            true,
            ScopeChannel::One,
            &mut pump,
            |channel| {
                requests.push(channel);
                Ok(())
            },
        ));
        assert_eq!(requests.len(), 1);

        bench.updated_unix_ms = 20;
        bench.lvdt = measured(20);
        bench.lvdt_channel = ScopeChannel::One;
        assert!(!pump_needle_measurement(
            &mut needle,
            &bench,
            None,
            true,
            ScopeChannel::One,
            &mut pump,
            |channel| {
                requests.push(channel);
                Ok(())
            },
        ));
        assert_eq!(requests.len(), 1);

        bench.scope_setup = InstrumentSetupState::Armed {
            applied_unix_ms: 30,
        };
        bench.updated_unix_ms = 30;
        assert!(pump_needle_measurement(
            &mut needle,
            &bench,
            None,
            true,
            ScopeChannel::One,
            &mut pump,
            |channel| {
                requests.push(channel);
                Ok(())
            },
        ));
        assert_eq!(requests.len(), 2);

        bench.applied_targets = BenchInstrumentTargets::ScopeOnly;
        bench.updated_unix_ms = 40;
        assert!(!pump_needle_measurement(
            &mut needle,
            &bench,
            None,
            true,
            ScopeChannel::One,
            &mut pump,
            |channel| {
                requests.push(channel);
                Ok(())
            },
        ));
        assert_eq!(requests.len(), 2);

        bench.updated_unix_ms = 50;
        bench.lvdt = measured(50);
        assert!(pump_needle_measurement(
            &mut needle,
            &bench,
            None,
            true,
            ScopeChannel::One,
            &mut pump,
            |channel| {
                requests.push(channel);
                Ok(())
            },
        ));
        assert_eq!(requests.len(), 3);

        assert!(!pump_needle_measurement(
            &mut needle,
            &bench,
            None,
            false,
            ScopeChannel::One,
            &mut pump,
            |channel| {
                requests.push(channel);
                Ok(())
            },
        ));
        assert_eq!(requests.len(), 3);
        assert!(pump_needle_measurement(
            &mut needle,
            &bench,
            None,
            true,
            ScopeChannel::One,
            &mut pump,
            |channel| {
                requests.push(channel);
                Ok(())
            },
        ));
        assert_eq!(requests.len(), 4);
    }

    #[test]
    fn needle_measurement_pump_does_not_retry_failed_request_without_trigger_change() {
        let piezo = PiezoViewState::default();
        let needle = piezo.needle.clone();
        let mut needle = needle.borrow_mut();
        let mut pump = NeedleMeasurementPump::default();
        let mut requests = 0;
        let mut bench = BenchInstrumentsUpdate {
            scope_setup: InstrumentSetupState::Staged {
                applied_unix_ms: 10,
            },
            updated_unix_ms: 10,
            ..Default::default()
        };
        assert!(pump_needle_measurement(
            &mut needle,
            &bench,
            None,
            true,
            ScopeChannel::One,
            &mut pump,
            |_| {
                requests += 1;
                Err(crate::needle_model::LvdtRequestError::rejected(
                    "Apply Scope Settings first.",
                ))
            },
        ));
        assert_eq!(requests, 1);
        bench.updated_unix_ms = 20;
        assert!(!pump_needle_measurement(
            &mut needle,
            &bench,
            None,
            true,
            ScopeChannel::One,
            &mut pump,
            |_| {
                requests += 1;
                Ok(())
            },
        ));
        assert_eq!(requests, 1);
        bench.scope_setup = InstrumentSetupState::Armed {
            applied_unix_ms: 30,
        };
        bench.updated_unix_ms = 30;
        assert!(pump_needle_measurement(
            &mut needle,
            &bench,
            None,
            true,
            ScopeChannel::One,
            &mut pump,
            |_| {
                requests += 1;
                Ok(())
            },
        ));
        assert_eq!(requests, 2);
    }

    #[test]
    fn camera_auto_connect_failure_classification_separates_permanent_and_transient() {
        let snapshot = |kind| Snapshot {
            session_errors: vec![SessionDiagnostic::from_kind(kind, "fixture")],
            ..Snapshot::default()
        };
        for permanent in [
            DiagnosticKind::CameraUnsupported,
            DiagnosticKind::CameraUnavailable,
        ] {
            assert_eq!(
                classify_camera_connect_failure(&snapshot(permanent)),
                AutoConnectFailureClass::Permanent
            );
        }
        for transient in [
            DiagnosticKind::CameraBusy,
            DiagnosticKind::CameraPermissionDenied,
            DiagnosticKind::CameraCommunicationFailure,
            DiagnosticKind::CameraOpenFailure,
        ] {
            assert_eq!(
                classify_camera_connect_failure(&snapshot(transient)),
                AutoConnectFailureClass::Transient
            );
        }
        assert_eq!(
            classify_camera_connect_failure(&Snapshot::default()),
            AutoConnectFailureClass::Transient
        );
    }

    #[test]
    fn cached_bench_state_read_does_not_flush_or_notify_supervisor() {
        let supervisor = Supervisor::new();
        supervisor.suppress_bench_spawn_for_test();
        let _control = supervisor.install_test_control_channel(Snapshot {
            recording_context_locked: true,
            ..Snapshot::default()
        });
        let targets = BenchInstrumentTargets::Both;
        let preset = native_instruments::BenchPreset::default();
        supervisor.sync_bench_requirements(crate::hardware_requirements::BenchRequirements::new(
            targets, preset, true,
        ));
        assert!(supervisor.pending_bench_setup_present_for_test());
        let subscription = supervisor.subscribe();
        assert!(subscription.wait_timeout(Duration::ZERO));
        let before = supervisor.bench_state();
        drop(cached_bench_state(&supervisor));
        assert!(!subscription.wait_timeout(Duration::ZERO));
        assert!(supervisor.pending_bench_setup_present_for_test());
        assert_eq!(
            supervisor.bench_setup_targets(),
            BenchInstrumentTargets::None
        );
        assert!(!supervisor.bench_displays_required());
        assert_eq!(supervisor.bench_state(), before);
        let bench = BenchInstrumentsUpdate {
            updated_unix_ms: 77,
            ..Default::default()
        };
        assert!(store_cached_bench_state(&supervisor, bench.clone()));
        assert_eq!(cached_bench_state(&supervisor).as_ref(), &bench);
        assert!(!store_cached_bench_state(&supervisor, bench.clone()));
        assert!(!subscription.wait_timeout(Duration::ZERO));
        assert!(supervisor.pending_bench_setup_present_for_test());
        assert_eq!(
            supervisor.bench_setup_targets(),
            BenchInstrumentTargets::None
        );
        assert!(!supervisor.bench_displays_required());
    }

    #[test]
    fn with_preferences_reports_poisoned_settings_and_preserves_valid_values() {
        use crate::playback_shortcuts::{PlaybackAction, PlaybackShortcuts};
        use crate::settings::{Settings, SettingsChanges};

        let preferences = std::sync::Arc::new(std::sync::Mutex::new(Settings::default()));
        let mut shortcuts = PlaybackShortcuts::default();
        shortcuts
            .set_bindings(PlaybackAction::TogglePlayback, vec!["p".into()])
            .expect("valid playback shortcut");
        let changed = Settings::default()
            .changed(SettingsChanges {
                playback_shortcuts: Some(shortcuts.clone()),
                default_centre_view: Some(crate::CentreView::Needle),
                ..Default::default()
            })
            .expect("changed settings");
        *preferences.lock().expect("lock preferences") = changed;
        let (actual_shortcuts, centre) = crate::with_preferences(&preferences, |settings| {
            (
                settings.playback_shortcuts().clone(),
                settings.default_centre_view(),
            )
        })
        .expect("valid preferences");
        assert_eq!(
            actual_shortcuts.bindings(PlaybackAction::TogglePlayback),
            &["p".to_owned()]
        );
        assert_eq!(centre, crate::CentreView::Needle);
        let poison_preferences = std::sync::Arc::clone(&preferences);
        let poisoned = std::thread::spawn(move || {
            let _guard = poison_preferences.lock().expect("lock preferences");
            std::panic::resume_unwind(Box::new("poison preferences"));
        });
        assert!(matches!(
            poisoned.join(),
            Err(payload) if payload.downcast_ref::<&str>() == Some(&"poison preferences")
        ));
        assert!(preferences.is_poisoned());
        assert_eq!(
            crate::with_preferences(&preferences, Settings::default_centre_view),
            Err(crate::UiStateLockError::PreferencesPoisoned)
        );
    }
}
