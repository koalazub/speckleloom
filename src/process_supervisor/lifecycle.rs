use super::*;

pub enum AdvanceSlot<T> {
    Ready(T),
    Advancing(T),
}

impl<T: Default> Default for AdvanceSlot<T> {
    fn default() -> Self {
        Self::Ready(T::default())
    }
}

impl<T> From<T> for AdvanceSlot<T> {
    fn from(state: T) -> Self {
        Self::Ready(state)
    }
}

impl<T: Default> AdvanceSlot<T> {
    pub fn state(&self) -> &T {
        match self {
            Self::Ready(state) | Self::Advancing(state) => state,
        }
    }

    pub fn state_mut(&mut self) -> &mut T {
        match self {
            Self::Ready(state) | Self::Advancing(state) => state,
        }
    }

    pub fn begin_advance(&mut self) -> bool {
        if matches!(self, Self::Advancing(_)) {
            return false;
        }
        let previous = std::mem::replace(self, Self::Advancing(T::default()));
        match previous {
            Self::Ready(state) => {
                *self = Self::Advancing(state);
                true
            }
            Self::Advancing(state) => {
                *self = Self::Advancing(state);
                false
            }
        }
    }

    pub fn finish_advance(&mut self) {
        if !matches!(self, Self::Advancing(_)) {
            return;
        }
        let previous = std::mem::replace(self, Self::Ready(T::default()));
        if let Self::Advancing(state) = previous {
            *self = Self::Ready(state);
        }
    }
}

pub struct AdvanceGuard<'a, T: Default>(pub(super) &'a Mutex<AdvanceSlot<T>>);

impl<T: Default> Drop for AdvanceGuard<'_, T> {
    fn drop(&mut self) {
        let mut slot = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        slot.finish_advance();
    }
}

#[derive(Clone)]
pub struct Supervisor {
    pub(super) inner: Arc<SnapshotStore>,
    pub(super) control: Arc<Mutex<Option<SyncSender<Control>>>>,
    pub(super) notifications: Arc<NotificationRegistry>,
    pub(super) event_latch: Arc<Mutex<Option<Arc<EventLatch>>>>,
    pub(super) replay: Arc<ReplaySubsystem>,
    pub(super) calibrated_recording: Arc<Mutex<AdvanceSlot<CalibratedRecordingState>>>,
    pub(super) recording_preparation: Arc<Mutex<AdvanceSlot<RecordingPreparation>>>,
    pub(super) bench: BenchSupervisor,
}

pub enum Control {
    Stop,
    Command(UiCommand, String, u32),
    StartRecording(Vec<u8>),
    Configuration(Vec<u8>, u64, u64),
    ReplayAnalysis(Vec<u8>, u64, u64),
    ReplayExportCancel(Vec<u8>, u64, u64),
    HotPixelBaseline(Vec<u8>, u64),
}

#[derive(Clone, Debug)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub output: PathBuf,
    pub telemetry: bool,
}

impl Supervisor {
    pub fn new() -> Self {
        let bench_state_path = bench_display_state_path();
        let persisted = load_persisted_capture(&bench_state_path);
        Self::with_bench_state(bench_state_path, persisted)
    }

    pub fn with_bench_state(bench_state_path: PathBuf, persisted: PersistedCapture) -> Self {
        Self {
            inner: Arc::new(SnapshotStore::new(Snapshot::default())),
            control: Arc::new(Mutex::new(None)),
            notifications: Arc::new(NotificationRegistry::default()),
            event_latch: Arc::new(Mutex::new(None)),
            replay: Arc::new(ReplaySubsystem::default()),
            calibrated_recording: Arc::new(Mutex::new(AdvanceSlot::default())),
            recording_preparation: Arc::new(Mutex::new(AdvanceSlot::default())),
            bench: BenchSupervisor::new(bench_state_path, persisted),
        }
    }

    #[cfg(test)]
    pub(crate) fn suppress_bench_spawn_for_test(&self) {
        self.bench.spawn_suppressed.store(true, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn pending_bench_setup_present_for_test(&self) -> bool {
        !matches!(
            *self
                .bench
                .pending_setup
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
            PendingBenchSetup::None
        )
    }

    pub fn subscribe(&self) -> SnapshotSubscription {
        self.notifications.subscribe()
    }

    pub fn snapshot(&self) -> Snapshot {
        self.snapshot_shared().as_ref().clone()
    }

    pub fn snapshot_shared(&self) -> Arc<Snapshot> {
        self.inner.shared()
    }

    pub fn bench_state_snapshot(&self) -> native_instruments::BenchInstrumentsUpdate {
        let lifecycle = self
            .bench
            .lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match &*lifecycle {
            BenchLifecycle::Active {
                handle,
                last_failure,
                ..
            } => {
                let mut state = handle.state();
                state.updated_unix_ms = self.bench.state_timestamp_unix_ms();
                if let Some(message) = last_failure {
                    state.wavegen_display = native_instruments::InstrumentDisplayState::Failed {
                        message: message.clone(),
                    };
                    state.scope_display = native_instruments::InstrumentDisplayState::Failed {
                        message: message.clone(),
                    };
                }
                state
            }
            BenchLifecycle::Starting { persisted, .. } => {
                native_instruments::BenchInstrumentsUpdate {
                    captured: persisted.captures(),
                    updated_unix_ms: self.bench.state_timestamp_unix_ms(),
                    ..native_instruments::BenchInstrumentsUpdate::default()
                }
            }
            BenchLifecycle::Failed {
                message,
                setup,
                persisted,
                ..
            } => {
                let setup_targets = setup.targets();
                native_instruments::BenchInstrumentsUpdate {
                    wavegen_display: native_instruments::InstrumentDisplayState::Failed {
                        message: message.clone(),
                    },
                    scope_display: native_instruments::InstrumentDisplayState::Failed {
                        message: message.clone(),
                    },
                    wavegen_setup: if setup_targets.includes_wavegen() {
                        native_instruments::InstrumentSetupState::Failed {
                            message: message.clone(),
                            technical_detail: message.clone(),
                        }
                    } else {
                        native_instruments::InstrumentSetupState::Idle
                    },
                    scope_setup: if setup_targets.includes_scope() {
                        native_instruments::InstrumentSetupState::Failed {
                            message: message.clone(),
                            technical_detail: message.clone(),
                        }
                    } else {
                        native_instruments::InstrumentSetupState::Idle
                    },
                    updated_unix_ms: self.bench.state_timestamp_unix_ms(),
                    captured: persisted.captures(),
                    ..native_instruments::BenchInstrumentsUpdate::default()
                }
            }
            BenchLifecycle::Stopped { persisted, .. } => {
                native_instruments::BenchInstrumentsUpdate {
                    captured: persisted.captures(),
                    updated_unix_ms: self.bench.state_timestamp_unix_ms(),
                    ..native_instruments::BenchInstrumentsUpdate::default()
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn install_test_control_channel(&self, snapshot: Snapshot) -> Receiver<Control> {
        let (sender, receiver) = mpsc::sync_channel(8);
        *self
            .control
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(sender);
        *self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = snapshot;
        self.notifications.notify();
        receiver
    }

    #[cfg(test)]
    pub(crate) fn accept_worker_configuration_state_for_test(
        &self,
        state: ConfigurationState,
    ) -> Result<(), String> {
        let mut snapshot = self.inner.lock().map_err(|_| "snapshot mutex poisoned")?;
        accept_configuration_state(&mut snapshot, state)?;
        drop(snapshot);
        self.notifications.notify();
        Ok(())
    }

    #[cfg(test)]
    pub fn start(&self, launch: Launch) -> Result<(), String> {
        self.start_source(launch, None)
    }

    pub fn start_source(
        &self,
        launch: Launch,
        source: Option<capture_protocol::Source>,
    ) -> Result<(), String> {
        let mut s = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(s.phase, Phase::Starting | Phase::Running | Phase::Stopping) {
            return Err("capture already active".into());
        }
        *s = Snapshot {
            phase: Phase::Starting,
            message: "Starting…".into(),
            source,
            recording_context: s.recording_context.clone(),
            recorded_context: s.recorded_context.clone(),
            recorded_context_path: s.recorded_context_path.clone(),
            ..Snapshot::default()
        };
        drop(s);
        self.replay.reset();
        *self
            .calibrated_recording
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = AdvanceSlot::default();
        let _ = self.cancel_recording_preparation_with_message("Capture restarted.".into());
        let _ = self.transition_recording_preparation(RecordingPreparationEvent::Reset);
        self.notifications.notify();
        let inner = Arc::clone(&self.inner);
        let (control, control_rx) = mpsc::sync_channel(8);
        *self
            .control
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(control);
        let notifications = Arc::clone(&self.notifications);
        let replay = Arc::clone(&self.replay);
        let event_latch = Arc::new(EventLatch::default());
        *self
            .event_latch
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::clone(&event_latch));
        let bench = self.bench_shared();
        let worker = thread::Builder::new()
            .name("capture-supervisor".into())
            .spawn(move || {
                run_worker(
                    launch,
                    inner,
                    control_rx,
                    notifications,
                    event_latch,
                    replay,
                    bench,
                )
            });
        match worker {
            Ok(_) => Ok(()),
            Err(e) => {
                let mut snapshot = self
                    .inner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                snapshot.phase = Phase::Error;
                snapshot.message = format!("Could not start supervisor: {e}");
                self.notifications.notify();
                *self
                    .control
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
                Err(e.to_string())
            }
        }
    }

    pub fn submit_configuration_state(&self, state: ConfigurationState) -> Result<(), String> {
        self.submit_configuration_state_with_reopen(state, false)
    }

    pub fn submit_camera_reopen_state(&self, state: ConfigurationState) -> Result<(), String> {
        self.submit_configuration_state_with_reopen(state, true)
    }

    pub(super) fn submit_camera_reopen_state_with_id(
        &self,
        state: ConfigurationState,
    ) -> Result<u64, String> {
        self.submit_configuration_state_with_calibration(state, true, None)
    }

    pub fn submit_hot_pixel_mask_application(
        &self,
        state: ConfigurationState,
        application: HotPixelMaskApplication,
    ) -> Result<u64, String> {
        self.submit_configuration_state_with_calibration(state, false, Some(application))
    }

    fn submit_configuration_state_with_reopen(
        &self,
        state: ConfigurationState,
        reopen: bool,
    ) -> Result<(), String> {
        self.submit_configuration_state_with_calibration(state, reopen, None)
            .map(|_| ())
    }

    fn submit_configuration_state_with_calibration(
        &self,
        mut state: ConfigurationState,
        reopen: bool,
        application: Option<HotPixelMaskApplication>,
    ) -> Result<u64, String> {
        let snapshot = self.snapshot();
        if snapshot.pending_configuration_request.is_some() {
            return Err("a camera configuration request is already pending".into());
        }
        let current = snapshot
            .configuration_state
            .as_ref()
            .ok_or_else(|| "physical camera controls require a ready, active camera".to_owned())?;
        if state.session_generation != current.session_generation {
            return Err("configuration session generation is stale".into());
        }
        if state.transport != current.transport {
            return Err("host transport changes require reopening the capture".into());
        }
        let previous_request_failed = current.request_id > current.acknowledged_request_id
            && matches!(
                current.apply_status,
                capture_protocol::wire::ApplyStatus::Rejected
                    | capture_protocol::wire::ApplyStatus::Failed
            );
        let retrying_previous_request = previous_request_failed
            && state.requested == current.requested
            && state.visualization == current.visualization;
        let retry_baseline = if previous_request_failed
            && (state.requested != current.requested || retrying_previous_request)
        {
            Some(
                snapshot
                    .acknowledged_configuration
                    .as_ref()
                    .ok_or_else(|| {
                        "the last acknowledged camera configuration is unavailable for retry"
                            .to_owned()
                    })?,
            )
        } else {
            None
        };
        let change_baseline = retry_baseline.unwrap_or(&current.requested);
        let sensor_changed = state.requested != *change_baseline;
        if snapshot.source != Some(capture_protocol::Source::Camera) && (sensor_changed || reopen) {
            return Err("physical camera controls require a ready, active camera; sensor configuration is unavailable for replay and synthetic sources".into());
        }
        if snapshot.source == Some(capture_protocol::Source::Camera)
            && (!snapshot.camera_ready || snapshot.phase != Phase::Running)
        {
            return Err("physical camera controls require a ready, active camera".into());
        }
        if (sensor_changed || reopen) && recording_locked(&snapshot) {
            return Err("trial-sensitive camera controls are locked during recording".into());
        }
        state.recording = current.recording.clone();
        if reopen {
            configuration::validate_reopen_sensor_configuration(
                change_baseline,
                &state.requested,
                snapshot
                    .device_capabilities
                    .as_ref()
                    .ok_or_else(|| "camera capabilities are not available".to_owned())?,
            )
            .map_err(|error| error.to_string())?;
        } else if sensor_changed {
            validate_live_sensor_changes(
                change_baseline,
                &state.requested,
                snapshot.device_capabilities.as_ref(),
            )?;
        }
        state.request_id = current.request_id.saturating_add(1).max(1);
        state.acknowledged_request_id = current.acknowledged_request_id;
        state.current = current.current.clone();
        state.current_origin = current.current_origin;
        state.applied = current.applied.clone();
        state.applied_origin = current.applied_origin;
        state.readback_mode = current.readback_mode;
        state.apply_status = capture_protocol::wire::ApplyStatus::Pending;
        state.error = None;
        configuration::validate_configuration_state(
            &state,
            Some(current.session_generation),
            Some(current.request_id),
            None,
        )
        .map_err(|error| error.to_string())?;
        let calibration_record = application
            .map(|application| {
                hot_pixel_calibration_record(
                    application,
                    state.request_id,
                    state.session_generation,
                    snapshot.hot_pixel.requested_generation(),
                    &state.requested.pixel_mask,
                )
            })
            .transpose()?;
        let mut outbound = state.clone();
        outbound.acknowledged_request_id = 0;
        let bytes = if reopen {
            configuration::encode_camera_reconnect_request(&outbound)
        } else {
            configuration::encode_configuration_state(&outbound)
        }
        .map_err(|error| error.to_string())?;
        let request = (state.session_generation, state.request_id);
        let sender = self
            .control
            .lock()
            .map_err(|_| "capture control is busy".to_owned())?
            .clone()
            .ok_or_else(|| "capture is not active".to_owned())?;
        let mut active = self
            .inner
            .lock()
            .map_err(|_| "capture state is unavailable".to_owned())?;
        if active.pending_configuration_request.is_some()
            || active.configuration_state.as_ref() != Some(current)
            || active.source != snapshot.source
        {
            return Err("configuration changed before the request could be admitted".into());
        }
        if active.phase != Phase::Running
            || active.source.is_none()
            || (active.source == Some(capture_protocol::Source::Camera) && !active.camera_ready)
        {
            return Err("configuration requires a ready, active capture source".into());
        }
        if (sensor_changed || reopen) && recording_locked(&active) {
            return Err("trial-sensitive camera controls are locked during recording".into());
        }
        let previous_error = active.configuration_error.take();
        active.pending_configuration_request = Some(request);
        active.pending_camera_reopen = reopen;
        active.configuration_state = Some(state);
        if let Err(error) = sender.try_send(Control::Configuration(bytes, request.0, request.1)) {
            active.pending_configuration_request = None;
            active.pending_camera_reopen = false;
            active.configuration_state = Some(current.clone());
            active.configuration_error = previous_error;
            return Err(match error {
                mpsc::TrySendError::Full(_) => "camera configuration queue is full".into(),
                mpsc::TrySendError::Disconnected(_) => "capture control is disconnected".into(),
            });
        }
        if reopen
            && let Some(cancellation) = active
                .hot_pixel
                .cancel(HotPixelBaselineCancellationReason::CameraReopen)
        {
            let _ = issue_hot_pixel_stop(&sender, cancellation.generation);
        }
        if let Some(record) = calibration_record {
            active.hot_pixel_calibration.begin_application(record);
        } else if reopen {
            active.hot_pixel_calibration.camera_reopen_submitted();
        } else {
            active
                .hot_pixel_calibration
                .invalidate(HotPixelCalibrationInvalidationReason::ConfigurationApplySubmitted);
        }
        drop(active);
        self.notifications.notify();
        self.signal_worker(WakeReason::Control);
        Ok(request.1)
    }
    pub fn stop(&self) {
        self.cancel_calibrated_recording(CalibratedRecordingCancellationReason::SourceNotReady);
        let _ = self.cancel_recording_preparation_with_message("Capture stopped.".into());
        self.cancel_hot_pixel_baseline(HotPixelBaselineCancellationReason::SourceNotReady);
        let mut shutdown = true;
        if let Some(tx) = self
            .control
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            match tx.try_send(Control::Stop) {
                Ok(()) => {
                    shutdown = false;
                    self.signal_worker(WakeReason::Control);
                }
                Err(mpsc::TrySendError::Full(_)) => {}
                Err(mpsc::TrySendError::Disconnected(_)) => {}
            }
        }
        if shutdown {
            self.signal_worker(WakeReason::Shutdown);
        }
    }

    pub fn command(
        &self,
        kind: UiCommand,
        path: String,
        accumulation_ms: u32,
    ) -> Result<(), String> {
        if kind == UiCommand::StartRecording {
            return self.start_recording(path, accumulation_ms);
        }
        if path.len() > 4096 {
            return Err("capture command path exceeds 4096 bytes".into());
        }
        let guard = self
            .control
            .lock()
            .map_err(|_| "capture control is busy".to_owned())?;
        let sender = guard
            .as_ref()
            .ok_or_else(|| "capture is not active".to_owned())?;
        sender
            .try_send(Control::Command(kind, path, accumulation_ms))
            .map_err(|_| "capture command queue is full".to_owned())?;
        self.signal_worker(WakeReason::Control);
        Ok(())
    }

    pub fn reconnect_piezo(&self) -> Result<(), String> {
        let snapshot = self.snapshot();
        if snapshot.phase != Phase::Running
            || snapshot.source != Some(capture_protocol::Source::Camera)
        {
            return Err("Start the camera preview before reconnecting the piezo.".into());
        }
        self.command(UiCommand::ReconnectPiezo, String::new(), 0)
    }

    pub fn update_recording_context(&self, context: RecordingContext) -> Result<(), String> {
        context.validate()?;
        let mut snapshot = self.inner.lock().map_err(|_| "snapshot mutex poisoned")?;
        if snapshot.recording_context_locked
            || (matches!(snapshot.phase, Phase::Running | Phase::Stopping)
                && recording_locked(&snapshot))
        {
            return Err(
                "Recording context is frozen until recording finishes or the source stops.".into(),
            );
        }
        snapshot.recording_context = context;
        drop(snapshot);
        self.notifications.notify();
        Ok(())
    }

    pub fn start_recording(&self, path: String, accumulation_ms: u32) -> Result<(), String> {
        if self.is_recording_preparation_active() {
            return Err(
                "Recording preparation is active. Let it start the recording or cancel it first."
                    .into(),
            );
        }
        let calibrated_active = self
            .calibrated_recording
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .state()
            .is_active();
        if calibrated_active {
            return Err(
                "Calibrate and Record is active. Let it start the recording or cancel it first."
                    .into(),
            );
        }
        self.start_recording_with_expected_context(path, accumulation_ms, None, None)
    }

    pub(super) fn start_recording_with_expected_context(
        &self,
        path: String,
        accumulation_ms: u32,
        expected_context: Option<&RecordingContext>,
        expected_bench_generation: Option<u64>,
    ) -> Result<(), String> {
        self.flush_pending_bench_setup();
        validate_recording_start_snapshot(
            &self
                .inner
                .lock()
                .map_err(|_| "snapshot mutex poisoned")?
                .clone(),
        )?;
        if self.bench_displays_required() {
            let bench = self.bench_state();
            if self.bench_display_gate(true, &bench).is_err() {
                self.ensure_bench_instruments_started();
                let refreshed = self.bench_state();
                self.bench_display_gate(true, &refreshed)?;
            }
        }
        let setup_targets = self.bench_setup_targets();
        if !setup_targets.is_empty() {
            let setup_preset = self.bench_setup_preset();
            let bench = self.bench_state();
            let expected_generation = match expected_bench_generation {
                Some(generation) => generation,
                None => match self.current_bench_arm_generation() {
                    Some(generation) => generation,
                    None => {
                        let mut blocked = bench.clone();
                        blocked.setup_generation = 0;
                        return match native_instruments::recording_setup_gate(
                            setup_targets,
                            1,
                            &setup_preset,
                            &blocked,
                        ) {
                            Err(error) => Err(error),
                            Ok(()) => Err(
                                "The bench presets have not been applied for this recording. Apply the presets again, then start recording."
                                    .into(),
                            ),
                        };
                    }
                },
            };
            native_instruments::recording_setup_gate(
                setup_targets,
                expected_generation,
                &setup_preset,
                &bench,
            )?;
        }
        let mut snapshot = self.inner.lock().map_err(|_| "snapshot mutex poisoned")?;
        validate_recording_start_snapshot(&snapshot)?;
        if expected_context.is_some_and(|context| snapshot.recording_context != *context) {
            return Err(
                "The recording context changed after the calibration admitted the recording; no recording was started."
                    .into(),
            );
        }
        let recorded_path = snapshot
            .diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.recording.path.as_deref());
        if recording_destination_matches(recorded_path, Some(path.as_str())) {
            return Err("Choose a new recording destination; this path was already used.".into());
        }
        let bytes = recording_context::encode_start_recording(
            &path,
            accumulation_ms,
            &snapshot.recording_context,
        )?;
        let sender = self
            .control
            .lock()
            .map_err(|_| "capture control is busy")?
            .clone()
            .ok_or("capture is not active")?;
        sender
            .try_send(Control::StartRecording(bytes))
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => "capture command queue is full",
                mpsc::TrySendError::Disconnected(_) => "capture control is disconnected",
            })?;
        snapshot.recorded_context = Some(snapshot.recording_context.clone());
        snapshot.recorded_context_path = Some(path);
        snapshot.recording_context_locked = true;
        drop(snapshot);
        if self.bench_displays_required() {
            self.bench_record_event(BenchEvent::RecordingStarted);
        }
        self.notifications.notify();
        self.signal_worker(WakeReason::Control);
        Ok(())
    }
    pub(super) fn signal_worker(&self, reason: WakeReason) {
        if let Some(latch) = self
            .event_latch
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            latch.signal(reason);
        }
    }
}

fn validate_recording_start_snapshot(snapshot: &Snapshot) -> Result<(), String> {
    if snapshot.phase != Phase::Running
        || !matches!(
            snapshot.source,
            Some(capture_protocol::Source::Camera | capture_protocol::Source::Synthetic)
        )
        || (snapshot.source == Some(capture_protocol::Source::Camera) && !snapshot.camera_ready)
    {
        return Err("Recording requires an active camera or synthetic source.".into());
    }
    if recording_locked(snapshot) {
        return Err("Recording state is unavailable or already active.".into());
    }
    if snapshot.pending_configuration_request.is_some() || snapshot.pending_camera_reopen {
        return Err("Wait for the camera settings request before starting a recording.".into());
    }
    Ok(())
}

pub fn set<T: SnapshotCell>(
    inner: &Arc<T>,
    notifications: &Arc<NotificationRegistry>,
    f: impl FnOnce(&mut Snapshot),
) {
    {
        let mut s = inner.lock_snapshot();
        f(&mut s);
        reconcile_hot_pixel_baseline_readiness(&mut s);
        drop(s);
        notifications.notify();
    }
}
