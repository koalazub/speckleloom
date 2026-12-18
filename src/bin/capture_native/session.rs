use std::{
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Instant,
};

use crate::diagnostic_category::DiagnosticCategory;
use capture_protocol_core::{configuration, wire};
use native_camera::{NativeCamera, NativeCameraRead};
use native_piezo::{PiezoBatch, PiezoReader};
use native_stream_types::{NativeDeviceInfo, SensorGeometry};

use super::{
    acquisition::{CameraReadPipeline, CameraReadProgress, CaptureWorkers, drain_piezo},
    camera_configuration::{
        ConfigurationRuntime, publish_pending_failures, reconcile_configuration_submission,
        reconcile_display_configuration_runtime,
    },
    camera_session::{CameraSession, NativeWorkerFailure},
    control::{WorkerCommand, start_control_reader},
    hot_pixel::HotPixelRuntime,
    mutex_poison::{MutexScope, lock_recovering},
    native_cleanup_owner, native_configuration, native_rerun,
    output::{
        OutputBus, device_capabilities_packet, publish_configuration_state, publish_error,
        ready_packet, transport_summary_text,
    },
    preview::{LatestSlot, PreviewInput, PreviewSettings, preview_worker, update_preview_slot},
    raw_recording::RawAbort,
    raw_recording::native_raw_admission_message,
    recorder_queue::{RecorderInput, RecorderQueue},
    recorder_worker::{RecordingCamera, RecordingStart, recorder_worker},
    rerun::{NativeRerunLifecycle, ViewerDeployment, handle_rerun_command, reap_native_rerun},
    runtime::RecordingRuntime,
    state::{
        StreamStats, lock_stream_stats, lock_stream_stats_observable, publish_lock_poison,
        recording_summary_text, reset_acquisition_stats_for_reopen,
        update_visualization_snapshot,
    },
};

pub(super) enum SessionStatus {
    Running,
    Shutdown,
    Failed(NativeWorkerFailure),
}

impl SessionStatus {
    pub(super) fn is_running(&self) -> bool {
        matches!(self, Self::Running)
    }

    pub(super) fn is_stopping(&self) -> bool {
        !self.is_running()
    }

    fn failure_message(&self) -> Option<String> {
        match self {
            Self::Failed(failure) => Some(failure.to_string()),
            Self::Running | Self::Shutdown => None,
        }
    }

    fn record_failure(&mut self, failure: NativeWorkerFailure) {
        if !matches!(self, Self::Failed(_)) {
            *self = Self::Failed(failure);
        }
    }

    fn replace_failure(&mut self, failure: NativeWorkerFailure) {
        *self = Self::Failed(failure);
    }
}

enum CommandAction {
    Continue,
    BreakCommands,
    ContinueCameraLoop,
    ExitCameraLoop,
}

#[allow(clippy::too_many_arguments)]
fn stop_active_raw_with_flush(
    camera: &NativeCamera,
    abort: Option<RawAbort>,
    recorder_queue: &Arc<RecorderQueue>,
    recording: &mut RecordingRuntime,
    stats: &Arc<Mutex<StreamStats>>,
    bus: &Arc<OutputBus>,
    preview_slot: &LatestSlot<PreviewInput>,
    preview_settings: &PreviewSettings,
    rerun: Option<&native_rerun::NativeRerun>,
    last_diagnostic_clock_us: &mut u64,
    hot_pixel: &mut HotPixelRuntime,
) -> bool {
    if recording.detach_active_raw(camera, abort).is_none() {
        return false;
    }
    let pending = camera.drain_pending_batches();
    for recorded in pending {
        let mut pipeline = CameraReadPipeline {
            stats,
            bus,
            preview_slot,
            preview_settings,
            rerun,
            recorder_queue,
            recording,
            last_diagnostic_clock_us,
            hot_pixel,
        };
        if let Err(error) = pipeline.route(Ok(NativeCameraRead::Recorded(recorded))) {
            publish_error(bus, error.category.clone(), &error.message);
        }
    }
    recording.deactivate_request();
    recording.finalize_detached_raw(stats, recorder_queue, bus);
    true
}

struct CommandContext<'a> {
    camera_session: &'a mut CameraSession,
    configuration: &'a mut ConfigurationRuntime,
    recording: &'a mut RecordingRuntime,
    hot_pixel: &'a mut HotPixelRuntime,
    rerun: &'a mut NativeRerunLifecycle,
    preview_settings: &'a mut PreviewSettings,
    preview_slot: &'a LatestSlot<PreviewInput>,
    stats: &'a Arc<Mutex<StreamStats>>,
    bus: &'a Arc<OutputBus>,
    recorder_queue: &'a Arc<RecorderQueue>,
    info: &'a NativeDeviceInfo,
    geometry: SensorGeometry,
    piezo_reader: &'a mut PiezoReader,
    piezo_receiver: &'a mut mpsc::Receiver<PiezoBatch>,
    last_diagnostic_clock_us: &'a mut u64,
    recording_capabilities_packet: &'a mut Option<Vec<u8>>,
    wake: &'a super::SessionWake,
    status: &'a mut SessionStatus,
}

impl CommandContext<'_> {
    fn dispatch(&mut self, command: WorkerCommand) -> Result<CommandAction, NativeWorkerFailure> {
        match command {
            WorkerCommand::StartRecording(path, requested_accumulation, context) => {
                let camera = self.camera_session.camera()?;
                let requires_reopen =
                    camera.recording_requires_reopen() || camera.configuration_quarantined();
                let ConfigurationRuntime {
                    current,
                    pending_sensor,
                    pending_display,
                    ..
                } = &mut *self.configuration;
                RecordingStart {
                    queue: self.recorder_queue.as_ref(),
                    camera: RecordingCamera::Connected(camera),
                    info: self.info,
                    pending_sensor,
                    pending_display: pending_display.is_pending(),
                    configuration: current,
                    capabilities_packet: self.recording_capabilities_packet.as_deref(),
                    requires_reopen,
                    recording: &mut *self.recording,
                    preview_settings: &mut *self.preview_settings,
                    preview_slot: self.preview_slot,
                    stats: self.stats,
                    bus: self.bus,
                    hot_pixel: self.hot_pixel.recording_evidence(),
                }
                .submit_with_context(&path, requested_accumulation, &context)
                .map_err(|failure| {
                    NativeWorkerFailure::categorized(
                        failure.category(),
                        failure.message().to_owned(),
                    )
                })?;
            }
            WorkerCommand::StopRecording => {
                if self.recording.raw_is_finalizing() {
                    return Ok(CommandAction::Continue);
                }
                if self.recording.raw_is_active() {
                    drain_piezo(
                        self.piezo_reader,
                        self.piezo_receiver,
                        self.recorder_queue,
                        &mut *self.recording,
                        self.rerun.session.as_ref(),
                        self.stats,
                        self.bus,
                    );
                    let camera = self.camera_session.camera()?;
                    stop_active_raw_with_flush(
                        camera,
                        None,
                        self.recorder_queue,
                        &mut *self.recording,
                        self.stats,
                        self.bus,
                        self.preview_slot,
                        self.preview_settings,
                        self.rerun.session.as_ref(),
                        self.last_diagnostic_clock_us,
                        self.hot_pixel,
                    );
                } else {
                    self.recording.deactivate_request();
                    if let Err(error) = self.recorder_queue.push_control(RecorderInput::Stop) {
                        publish_error(
                            self.bus,
                            DiagnosticCategory::RecordingStop,
                            &error.to_string(),
                        );
                    }
                }
            }
            WorkerCommand::PausePreview => {
                self.preview_settings.paused = true;
                self.preview_settings.generation =
                    self.preview_settings.generation.saturating_add(1);
                update_preview_slot(
                    self.preview_slot,
                    self.stats,
                    self.bus,
                    self.preview_settings,
                    None,
                );
            }
            WorkerCommand::ResumePreview => {
                self.preview_settings.paused = false;
                self.preview_settings.generation =
                    self.preview_settings.generation.saturating_add(1);
                update_preview_slot(
                    self.preview_slot,
                    self.stats,
                    self.bus,
                    self.preview_settings,
                    None,
                );
            }
            command @ (WorkerCommand::EnableRerun | WorkerCommand::DisableRerun) => {
                handle_rerun_command(
                    &mut *self.rerun,
                    command,
                    self.geometry,
                    self.stats,
                    self.bus,
                );
            }
            #[cfg(test)]
            command @ WorkerCommand::RecordRerun(_) => {
                handle_rerun_command(
                    &mut *self.rerun,
                    command,
                    self.geometry,
                    self.stats,
                    self.bus,
                );
            }
            command @ (WorkerCommand::Configure(_) | WorkerCommand::Reconnect(_)) => {
                return self.handle_configuration_command(command);
            }
            WorkerCommand::StartHotPixelBaseline(generation) => {
                self.hot_pixel.start_baseline(
                    self.recording.is_requested(),
                    generation,
                    self.geometry,
                    self.bus,
                )?;
            }
            WorkerCommand::StopHotPixelBaseline(generation) => {
                self.hot_pixel
                    .stop_baseline(generation, self.geometry, self.bus)?;
            }
            WorkerCommand::ReconnectPiezo => {
                if self.recording.is_requested()
                    || self.recorder_queue.has_pending_control_operations()
                {
                    publish_error(
                        self.bus,
                        DiagnosticCategory::PiezoReconnect,
                        "piezo reconnect is unavailable while recording is active or starting",
                    );
                    return Ok(CommandAction::Continue);
                }
                if let Err(error) = self.piezo_reader.try_shutdown() {
                    publish_error(self.bus, DiagnosticCategory::PiezoReconnect, &error);
                }
                let (next_reader, next_receiver) =
                    PiezoReader::start_with_wake(Arc::clone(self.wake));
                *self.piezo_reader = next_reader;
                *self.piezo_receiver = next_receiver;
                drain_piezo(
                    self.piezo_reader,
                    self.piezo_receiver,
                    self.recorder_queue,
                    &mut *self.recording,
                    self.rerun.session.as_ref(),
                    self.stats,
                    self.bus,
                );
            }
            WorkerCommand::Shutdown => {
                *self.status = SessionStatus::Shutdown;
                return Ok(CommandAction::BreakCommands);
            }
            WorkerCommand::Unsupported(message) => {
                publish_error(self.bus, DiagnosticCategory::UnsupportedControl, &message);
            }
            WorkerCommand::Fatal(message) => {
                self.status
                    .replace_failure(NativeWorkerFailure::state(message));
                return Ok(CommandAction::BreakCommands);
            }
        }
        Ok(CommandAction::Continue)
    }

    fn handle_configuration_command(
        &mut self,
        command: WorkerCommand,
    ) -> Result<CommandAction, NativeWorkerFailure> {
        let (reconnect, request) = match command {
            WorkerCommand::Configure(request) => (false, request),
            WorkerCommand::Reconnect(request) => (true, request),
            _ => {
                publish_error(
                    self.bus,
                    DiagnosticCategory::Control,
                    "unexpected configuration command",
                );
                return Ok(CommandAction::Continue);
            }
        };
        let Some(previous) = self.configuration.state().cloned() else {
            publish_error(
                self.bus,
                DiagnosticCategory::ConfigurationUnavailable,
                "native camera controls are unavailable for this model",
            );
            return Ok(CommandAction::Continue);
        };
        let (recording_phase, poison) = {
            let (stats, poison) =
                lock_stream_stats_observable(self.stats, MutexScope::SessionStats);
            (stats.recording.phase(), poison)
        };
        if let Some(poison) = poison {
            publish_lock_poison(self.bus, &poison);
            return Err(NativeWorkerFailure::state(poison.to_string()));
        }
        let pending_recording_control = self.recorder_queue.has_pending_control_operations();
        let display_generation = self.preview_settings.generation.saturating_add(1);
        let decision = self.configuration.apply_request_with_display_generation(
            request.clone(),
            reconnect,
            self.recording.is_requested(),
            recording_phase,
            pending_recording_control,
            display_generation,
        );
        match decision {
            native_acquisition::CameraConfigurationDecision::Unavailable => {
                publish_error(
                    self.bus,
                    DiagnosticCategory::ConfigurationUnavailable,
                    "native camera controls are unavailable for this model",
                );
                return Ok(CommandAction::Continue);
            }
            native_acquisition::CameraConfigurationDecision::StaleGeneration => {
                publish_error(
                    self.bus,
                    DiagnosticCategory::ConfigurationStale,
                    "configuration session generation is stale",
                );
                return Ok(CommandAction::Continue);
            }
            native_acquisition::CameraConfigurationDecision::StaleRequestId => {
                publish_error(
                    self.bus,
                    DiagnosticCategory::ConfigurationStale,
                    "configuration request ID is stale or duplicated",
                );
                return Ok(CommandAction::Continue);
            }
            native_acquisition::CameraConfigurationDecision::PendingCallOutstanding => {
                let rejected = native_configuration::rejected_state(
                    request,
                    &previous,
                    "a previous camera configuration call is still pending".to_owned(),
                );
                publish_configuration_state(self.bus, &rejected)?;
                self.configuration.replace(rejected);
                return Ok(CommandAction::Continue);
            }
            native_acquisition::CameraConfigurationDecision::TransportRequiresReopen => {
                let rejected = native_configuration::rejected_state(
                    request,
                    &previous,
                    "native transport changes require an explicit reopen and are not applied live"
                        .to_owned(),
                );
                publish_configuration_state(self.bus, &rejected)?;
                self.configuration.replace(rejected);
                return Ok(CommandAction::Continue);
            }
            native_acquisition::CameraConfigurationDecision::InvalidVisualization(message) => {
                let rejected = native_configuration::rejected_state(request, &previous, message);
                publish_configuration_state(self.bus, &rejected)?;
                self.configuration.replace(rejected);
                return Ok(CommandAction::Continue);
            }
            native_acquisition::CameraConfigurationDecision::Rejected { .. } => {
                if let Some(state) = self.configuration.state().cloned() {
                    publish_configuration_state(self.bus, &state)?;
                }
                return Ok(CommandAction::Continue);
            }
            native_acquisition::CameraConfigurationDecision::Unchanged => {
                if let Some(state) = self.configuration.state().cloned() {
                    publish_configuration_state(self.bus, &state)?;
                }
                return Ok(CommandAction::Continue);
            }
            native_acquisition::CameraConfigurationDecision::BeginDisplayApply { generation } => {
                self.preview_settings.accumulation_ms = request.visualization.accumulation_ms;
                self.preview_settings.target_fps = request.visualization.target_fps;
                self.preview_settings.display_mode = request.visualization.display_mode;
                self.preview_settings.display_preset = request.visualization.display_preset;
                self.preview_settings.generation = generation;
                self.rerun.target_fps = request.visualization.target_fps;
                if let Some(session) = self.rerun.session.as_ref() {
                    session.set_target_fps(request.visualization.target_fps);
                }
                update_preview_slot(
                    self.preview_slot,
                    self.stats,
                    self.bus,
                    self.preview_settings,
                    None,
                );
                return Ok(CommandAction::Continue);
            }
            native_acquisition::CameraConfigurationDecision::BeginSensorApply => {
                let sensor =
                    match native_configuration::native_sensor_configuration(&request.requested) {
                        Ok(sensor) => sensor,
                        Err(error) => {
                            if self.configuration.pending_sensor.take_pending().is_none() {
                                publish_error(
                                    self.bus,
                                    DiagnosticCategory::ConfigurationSubmission,
                                    "registered configuration request was missing",
                                );
                            }
                            let rejected =
                                native_configuration::rejected_state(request, &previous, error);
                            publish_configuration_state(self.bus, &rejected)?;
                            self.configuration.replace(rejected);
                            return Ok(CommandAction::Continue);
                        }
                    };
                let Some(ticket) = self
                    .configuration
                    .pending_sensor
                    .pending()
                    .map(|pending| pending.ticket)
                else {
                    publish_error(
                        self.bus,
                        DiagnosticCategory::ConfigurationSubmission,
                        "registered configuration request was missing",
                    );
                    return Ok(CommandAction::Continue);
                };
                match self
                    .camera_session
                    .camera_mut()?
                    .submit_sensor_configuration(ticket, &sensor)
                {
                    Ok(()) => self.hot_pixel.invalidate_for_mask_apply(),
                    Err(error) => {
                        let Some(pending_request) =
                            self.configuration.pending_sensor.take_pending()
                        else {
                            publish_error(
                                self.bus,
                                DiagnosticCategory::ConfigurationSubmission,
                                "registered configuration request was missing",
                            );
                            return Ok(CommandAction::Continue);
                        };
                        let rejected = native_configuration::rejected_state(
                            pending_request.requested,
                            &pending_request.previous,
                            error.to_string(),
                        );
                        publish_configuration_state(self.bus, &rejected)?;
                        self.configuration.replace(rejected);
                    }
                }
                return Ok(CommandAction::Continue);
            }
            native_acquisition::CameraConfigurationDecision::BeginReopen => {}
        }
        let sensor = match native_configuration::native_sensor_configuration(&request.requested) {
            Ok(sensor) => sensor,
            Err(error) => {
                let rejected = native_configuration::rejected_state(request, &previous, error);
                publish_configuration_state(self.bus, &rejected)?;
                self.configuration.replace(rejected);
                return Ok(CommandAction::Continue);
            }
        };
        let generation = match self
            .configuration
            .next_generation(native_configuration::session_generation())
        {
            Ok(generation) => generation,
            Err(error) => {
                let message = error.to_string();
                let failed =
                    native_configuration::failed_state(request, &previous, message.clone());
                publish_configuration_state(self.bus, &failed)?;
                self.status
                    .replace_failure(NativeWorkerFailure::categorized(
                        DiagnosticCategory::CameraConfiguration,
                        message,
                    ));
                return Ok(CommandAction::ExitCameraLoop);
            }
        };
        let pending = native_configuration::pending_state(request.clone(), &previous);
        publish_configuration_state(self.bus, &pending)?;
        self.preview_settings.generation = self.preview_settings.generation.saturating_add(1);
        update_preview_slot(
            self.preview_slot,
            self.stats,
            self.bus,
            self.preview_settings,
            None,
        );
        reset_acquisition_stats_for_reopen(self.stats);
        self.hot_pixel.cancel(self.bus)?;
        self.hot_pixel.invalidate_for_camera_reopen();
        self.rerun.pending_start = None;
        if let Some(session) = self.rerun.session.as_ref() {
            session.request_shutdown();
        }
        *self.last_diagnostic_clock_us = 0;
        self.bus.force_diagnostics();
        let reopened = self.camera_session.reopen(&sensor);
        if let Err(error) = reopened {
            let category = error.category();
            let message = format!("camera reopen failed: {error}");
            let failed = native_configuration::failed_state(request, &previous, message.clone());
            publish_configuration_state(self.bus, &failed)?;
            publish_error(self.bus, category.clone(), &message);
            self.status
                .replace_failure(NativeWorkerFailure::categorized(category, message));
            return Ok(CommandAction::ExitCameraLoop);
        }
        if let Err(poison) = self.camera_session.wake_cancel() {
            publish_lock_poison(self.bus, &poison);
            return Err(NativeWorkerFailure::state(poison.to_string()));
        }
        let reopened_state = match native_configuration::reopened_configuration_state(
            self.camera_session.camera()?,
            &previous,
            generation,
        ) {
            Ok(state) => state,
            Err(error) => {
                let message = format!("could not establish reopened camera state: {error}");
                let failed =
                    native_configuration::failed_state(request, &previous, message.clone());
                publish_configuration_state(self.bus, &failed)?;
                self.status
                    .replace_failure(NativeWorkerFailure::categorized(
                        DiagnosticCategory::CameraConfiguration,
                        message,
                    ));
                return Ok(CommandAction::ExitCameraLoop);
            }
        };
        let reopened_info = self.camera_session.info().clone();
        let reopened_capabilities = native_configuration::evk4_capabilities()?;
        let reopened_capabilities_packet = device_capabilities_packet(&reopened_capabilities)?;
        self.bus
            .publish_critical(ready_packet(&reopened_info, 0)?)?;
        self.bus
            .publish_critical(reopened_capabilities_packet.clone())?;
        publish_configuration_state(self.bus, &reopened_state)?;
        *self.recording_capabilities_packet = Some(reopened_capabilities_packet);
        self.configuration.replace(reopened_state);
        self.bus.set_session_generation(generation);
        self.bus.force_diagnostics();
        Ok(CommandAction::ContinueCameraLoop)
    }
}

pub(super) fn run_camera(
    accumulation_ms: u32,
    preview_fps: u16,
    bus: Arc<OutputBus>,
    stats: Arc<Mutex<StreamStats>>,
    recorder_queue: Arc<RecorderQueue>,
    interrupts: &super::interrupts::InterruptNotifications,
) -> Result<u64, NativeWorkerFailure> {
    native_configuration::validate_visualization_settings(&configuration::VisualizationSettings {
        accumulation_ms,
        target_fps: preview_fps,
        ..Default::default()
    })
    .map_err(|error| {
        NativeWorkerFailure::categorized(DiagnosticCategory::CameraConfiguration, error)
    })?;
    let mut camera_session = CameraSession::open()?;
    let info = camera_session.info().clone();
    let diagnostic_session_generation = native_configuration::session_generation();
    bus.set_session_generation(diagnostic_session_generation);
    let geometry = match info.sensor_geometry() {
        Ok(geometry) => geometry,
        Err(error) => {
            let mut message = format!("camera reported invalid sensor dimensions: {error}");
            if let Err(cleanup_error) = native_cleanup_owner::begin_cleanup() {
                message = format!("{message}; {cleanup_error}");
            }
            return Err(message.into());
        }
    };
    let transport_telemetry = camera_session.camera()?.transport_telemetry_handle();
    let preview_slot = Arc::new(LatestSlot::new());
    {
        let (mut status, poison) =
            lock_stream_stats_observable(&stats, MutexScope::SessionStats);
        status.preview.accumulation_ms = accumulation_ms;
        drop(status);
        if let Some(poison) = poison {
            publish_lock_poison(&bus, &poison);
            return Err(NativeWorkerFailure::state(poison.to_string()));
        }
    }
    let preview_thread = {
        let input = Arc::clone(&preview_slot);
        let stats = Arc::clone(&stats);
        let bus = Arc::clone(&bus);
        thread::spawn(move || {
            preview_worker(input, geometry, accumulation_ms, preview_fps, stats, bus)
        })
    };
    let recorder_thread = {
        let info = info.clone();
        let queue = Arc::clone(&recorder_queue);
        let stats = Arc::clone(&stats);
        let bus = Arc::clone(&bus);
        thread::spawn(move || recorder_worker(info, queue, stats, bus))
    };
    let mut workers = CaptureWorkers {
        preview_input: Arc::clone(&preview_slot),
        recording_input: Arc::clone(&recorder_queue),
        preview: Some(preview_thread),
        recording: Some(recorder_thread),
    };
    let mut configuration = ConfigurationRuntime::default();
    let mut recording_capabilities_packet = None;
    let camera_cancel = camera_session.cancel_handle();
    let wake_bus = Arc::clone(&bus);
    let wake: super::SessionWake = Arc::new(move || {
        let (cancel, poison) =
            lock_recovering(&camera_cancel, MutexScope::CameraCancel);
        cancel.wake();
        drop(cancel);
        if let Some(poison) = poison {
            publish_lock_poison(&wake_bus, &poison);
            wake_bus.force_diagnostics();
        }
    });
    bus.set_wake(Arc::clone(&wake));
    interrupts.set_wake(Arc::clone(&wake));
    let command_wake = Arc::clone(&wake);
    let (command_sender, command_receiver) = mpsc::sync_channel(16);
    let command_reader = start_control_reader(command_sender, move || {
        command_wake();
    });
    let mut preview_settings = PreviewSettings {
        accumulation_ms,
        target_fps: preview_fps,
        paused: false,
        generation: 0,
        display_mode: wire::DisplayMode::Manual,
        display_preset: wire::DisplayPreset::Balanced,
    };
    let mut recording = RecordingRuntime::default();
    let mut status = SessionStatus::Running;
    let mut last_diagnostic_clock_us = 0;
    let (mut piezo_reader, mut piezo_receiver) = PiezoReader::start_with_wake(Arc::clone(&wake));
    let mut rerun_lifecycle = NativeRerunLifecycle::with_signal_config(
        ViewerDeployment::OwnedViewer,
        super::LIVE_SIGNAL_CONFIG,
    );
    rerun_lifecycle.target_fps = preview_fps;
    rerun_lifecycle.wake = Arc::clone(&wake);
    let mut hot_pixel = HotPixelRuntime::new(capture_protocol_core::HotPixelProfileState::Legacy)?;

    let session_result = (|| -> Result<(), NativeWorkerFailure> {
        bus.publish_critical(ready_packet(&info, 0)?)?;
        let capabilities = if camera_session
            .camera()?
            .capabilities()
            .configuration
            .live_update
        {
            let initial = native_configuration::initial_configuration_state(
                camera_session.camera()?,
                diagnostic_session_generation,
                accumulation_ms,
                preview_fps,
            )?;
            configuration.current.replace(initial);
            native_configuration::evk4_capabilities()?
        } else {
            native_configuration::evk3_hd_capabilities()?
        };
        let packet = device_capabilities_packet(&capabilities)?;
        bus.publish_critical(packet.clone())?;
        recording_capabilities_packet = Some(packet);
        if let Some(state) = configuration.state() {
            bus.set_session_generation(state.session_generation);
            publish_configuration_state(&bus, state)?;
        }
        hot_pixel = HotPixelRuntime::new(capabilities.hot_pixel_profile)?;
        bus.force_diagnostics();

        'camera_loop: loop {
            recording.poll_raw_finalization(&stats, &recorder_queue, &bus);
            if let Some(error) = bus.output_error() {
                status.replace_failure(NativeWorkerFailure::state(error));
            }
            if recorder_queue.admission_failure().is_some()
                || lock_stream_stats(&stats, MutexScope::SessionStats)
                    .recording
                    .derived
                    .is_unavailable()
            {
                recording.deactivate_request();
            }
            if let Some(message) = recorder_queue.take_raw_fatal_failure()
                && recording.raw_is_active()
            {
                let camera = camera_session.camera()?;
                stop_active_raw_with_flush(
                    camera,
                    Some(RawAbort::Failure(message)),
                    &recorder_queue,
                    &mut recording,
                    &stats,
                    &bus,
                    &preview_slot,
                    &preview_settings,
                    rerun_lifecycle.session.as_ref(),
                    &mut last_diagnostic_clock_us,
                    &mut hot_pixel,
                );
            }
            if recording.raw_is_active()
                && let Some(failure) = camera_session.camera()?.raw_admission_failure()
            {
                let message = native_raw_admission_message(&failure);
                let camera = camera_session.camera()?;
                stop_active_raw_with_flush(
                    camera,
                    Some(RawAbort::Failure(message)),
                    &recorder_queue,
                    &mut recording,
                    &stats,
                    &bus,
                    &preview_slot,
                    &preview_settings,
                    rerun_lifecycle.session.as_ref(),
                    &mut last_diagnostic_clock_us,
                    &mut hot_pixel,
                );
            }
            reconcile_display_configuration_runtime(&mut configuration, &stats, &bus)?;
            if let Err(error) = reconcile_configuration_submission(
                camera_session.camera_mut()?,
                &mut configuration,
                &bus,
            ) {
                status.replace_failure(NativeWorkerFailure::categorized(
                    DiagnosticCategory::CameraConfiguration,
                    format!("could not reconcile camera configuration: {error}"),
                ));
            }
            if status.is_running() {
                loop {
                    match command_receiver.try_recv() {
                        Ok(command) => {
                            let mut context = CommandContext {
                                camera_session: &mut camera_session,
                                configuration: &mut configuration,
                                recording: &mut recording,
                                hot_pixel: &mut hot_pixel,
                                rerun: &mut rerun_lifecycle,
                                preview_settings: &mut preview_settings,
                                preview_slot: &preview_slot,
                                stats: &stats,
                                bus: &bus,
                                recorder_queue: &recorder_queue,
                                info: &info,
                                geometry,
                                piezo_reader: &mut piezo_reader,
                                piezo_receiver: &mut piezo_receiver,
                                last_diagnostic_clock_us: &mut last_diagnostic_clock_us,
                                recording_capabilities_packet: &mut recording_capabilities_packet,
                                wake: &wake,
                                status: &mut status,
                            };
                            match context.dispatch(command)? {
                                CommandAction::Continue => {}
                                CommandAction::BreakCommands => break,
                                CommandAction::ContinueCameraLoop => continue 'camera_loop,
                                CommandAction::ExitCameraLoop => break 'camera_loop,
                            }
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            status = SessionStatus::Shutdown;
                            break;
                        }
                    }
                }
            }
            if let Err(error) = reconcile_configuration_submission(
                camera_session.camera_mut()?,
                &mut configuration,
                &bus,
            ) {
                status.replace_failure(NativeWorkerFailure::categorized(
                    DiagnosticCategory::CameraConfiguration,
                    format!("could not reconcile camera configuration: {error}"),
                ));
            }
            if status.is_stopping() {
                break;
            }
            if let Some(poison) = interrupts.take_poison() {
                publish_lock_poison(&bus, &poison);
                status.replace_failure(NativeWorkerFailure::state(poison.to_string()));
                break;
            }
            if interrupts.take_interrupted() {
                status = SessionStatus::Shutdown;
                break;
            }
            reap_native_rerun(&mut rerun_lifecycle, geometry, &stats, &bus);
            drain_piezo(
                &piezo_reader,
                &piezo_receiver,
                &recorder_queue,
                &mut recording,
                rerun_lifecycle.session.as_ref(),
                &stats,
                &bus,
            );
            let read = {
                let active = camera_session.camera_mut()?;
                match active.configuration_call_deadline() {
                    Some(deadline) => active
                        .next_batch_timeout(deadline.saturating_duration_since(Instant::now())),
                    None => active.next_batch(),
                }
            };
            let progress = CameraReadPipeline {
                stats: &stats,
                bus: &bus,
                preview_slot: &preview_slot,
                preview_settings: &preview_settings,
                rerun: rerun_lifecycle.session.as_ref(),
                recorder_queue: &recorder_queue,
                recording: &mut recording,
                last_diagnostic_clock_us: &mut last_diagnostic_clock_us,
                hot_pixel: &mut hot_pixel,
            }
            .route(read);
            match progress {
                Ok(CameraReadProgress::Continue) => {}
                Ok(CameraReadProgress::Finished) => {
                    if let Err(error) = reconcile_configuration_submission(
                        camera_session.camera_mut()?,
                        &mut configuration,
                        &bus,
                    ) {
                        status.replace_failure(NativeWorkerFailure::categorized(
                            DiagnosticCategory::CameraConfiguration,
                            format!(
                                "could not reconcile camera configuration after close: {error}"
                            ),
                        ));
                    }
                    if !configuration.pending_sensor.is_pending() {
                        break;
                    }
                }
                Err(camera_error) => {
                    let category = camera_error.category;
                    status.replace_failure(NativeWorkerFailure::categorized(
                        category.clone(),
                        camera_error.message.clone(),
                    ));
                    if let Err(reconciliation_error) = reconcile_configuration_submission(
                        camera_session.camera_mut()?,
                        &mut configuration,
                        &bus,
                    ) {
                        status.replace_failure(NativeWorkerFailure::categorized(
                            category,
                            format!(
                                "{}; configuration reconciliation failed: {reconciliation_error}",
                                camera_error.message
                            ),
                        ));
                    }
                    if !configuration.pending_sensor.is_pending() {
                        break;
                    }
                }
            }
        }
        Ok(())
    })();

    if let Err(error) = hot_pixel.cancel(&bus) {
        status.record_failure(NativeWorkerFailure::state(error.to_string()));
    }
    if let Err(error) = native_cleanup_owner::begin_cleanup() {
        status.record_failure(error.into());
    }
    if let Err(error) = session_result {
        status.replace_failure(error);
    }
    publish_pending_failures(&mut configuration, &bus);
    if let Err(poison) = camera_session.interrupt_cancel() {
        publish_lock_poison(&bus, &poison);
        status.record_failure(NativeWorkerFailure::state(poison.to_string()));
    }
    let rerun_cleanup = rerun_lifecycle.session.take().map(|session| {
        session.request_shutdown();
        let stopping = session.snapshot();
        let worker = thread::spawn(move || session.shutdown());
        (stopping, worker)
    });
    drop(command_reader);
    drain_piezo(
        &piezo_reader,
        &piezo_receiver,
        &recorder_queue,
        &mut recording,
        None,
        &stats,
        &bus,
    );
    let piezo_shutdown_error = piezo_reader.try_shutdown().err();
    drain_piezo(
        &piezo_reader,
        &piezo_receiver,
        &recorder_queue,
        &mut recording,
        None,
        &stats,
        &bus,
    );
    if let Some(error) = piezo_shutdown_error {
        eprintln!("native piezo shutdown surfaced a failed reader: {error}");
    }
    let raw_join_failure = recording.join_finalization_for_shutdown(&stats, &recorder_queue, &bus);
    let raw_shutdown_failure = {
        let abort = match status.failure_message() {
            Some(message) => super::raw_recording::RawAbort::Failure(message),
            None => super::raw_recording::RawAbort::Operator(
                "capture stopped before the raw EVT3 evidence completion marker was written".into(),
            ),
        };
        let camera = match camera_session.camera() {
            Ok(camera) => Some(camera),
            Err(error) => {
                status.record_failure(error);
                None
            }
        };
        recording.abort_active_raw_for_shutdown(camera, abort, &stats, &bus)
    };
    let recorder_error = raw_shutdown_failure
        .or(raw_join_failure)
        .map(|failure| failure.message().to_owned())
        .or_else(|| status.failure_message());
    if let Err(error) = workers.finish(recorder_error) {
        status.record_failure(NativeWorkerFailure::state(error.to_string()));
    }
    drop(camera_session);
    let (recording_summary, recording_poison) = {
        let (stats, poison) =
            lock_stream_stats_observable(&stats, MutexScope::SessionStats);
        (recording_summary_text(&stats.recording), poison)
    };
    if let Some(poison) = recording_poison {
        publish_lock_poison(&bus, &poison);
    }
    eprintln!("NATIVE_RECORDING {recording_summary}");
    eprintln!(
        "NATIVE_TRANSPORT {}",
        transport_summary_text(
            &transport_telemetry.snapshot(),
            native_camera::NATIVE_TRANSPORT_BUDGET
        )
    );
    if let Some((mut stopping, worker)) = rerun_cleanup {
        let finished = match worker.join() {
            Ok(snapshot) => snapshot,
            Err(_) => {
                stopping.phase = native_rerun::Phase::Failed;
                stopping.error = Some("native Rerun shutdown worker panicked".into());
                stopping
            }
        };
        if let Some(error) = finished.error.as_ref() {
            status.record_failure(NativeWorkerFailure::state(error.clone()));
            publish_error(&bus, DiagnosticCategory::Visualization, error);
        }
        update_visualization_snapshot(&stats, &bus, &finished);
    }
    let total_events =
        lock_stream_stats(&stats, MutexScope::SessionStats).acquisition.total_events;
    match status {
        SessionStatus::Failed(failure) => Err(failure),
        SessionStatus::Running | SessionStatus::Shutdown => Ok(total_events),
    }
}
