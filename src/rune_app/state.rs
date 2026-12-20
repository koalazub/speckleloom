use std::collections::VecDeque;
use std::path::PathBuf;

use app_service_core::{
    HardwareDomain, HardwareObservation, HardwarePresence, PreparationStep, Settings,
    SettingsCommand,
};
use capture_protocol_core::recording_context::RecordingContext;
use rune::{KeyEvent, Tx, Waker};

use crate::needle_model::LvdtRequestGate;
use crate::rune_app::plots::LvdtObservation;

use crate::rune_app::{
    bridge::{
        AutoConnectFailureClass, BridgeError, CameraCandidate, CameraSelector, DEFAULT_PREVIEW_FPS,
        LinkStatus, NativeEventJobKind, NativeEventJobSnapshot, ReplayAnalysisOperation,
        ReplayPlaybackOptions, ReplayProgressRecord, ReplayRequestId, ReplayResultRecord,
        RerunLinkTarget, ServiceBridge, ShutdownAction, ShutdownIntent, ShutdownOutcome,
        ShutdownSnapshot, SourceLaunchRequest, SupervisorSnapshot, VoiceListenerSnapshot,
    },
    device_controls::DeviceControlsState,
    plots::PlotsState,
    preview::PreviewState,
    recording_context::RecordingContextState,
    replay::ReplayState,
    settings::SettingsState,
    shell::{self, ShellState},
    windows::WindowsState,
};

#[derive(Default)]
pub struct BaseState {
    pub revision: u64,
    pub bridge: ServiceBridge,
}

impl BaseState {
    pub fn setup(&mut self, waker: Waker) {
        self.bridge.setup(waker);
    }

    pub fn poll(&mut self, clock: f64, tx: &mut Tx) -> bool {
        self.bridge.poll(clock, tx)
    }

    pub fn on_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        self.bridge.on_key(event, tx)
    }
}

pub(crate) fn headless_runtime_active() -> bool {
    rune::credentials::headless_runtime_noted() || rune::is_headless()
}

#[derive(Default)]
pub struct AppState {
    pub base: BaseState,
    pub windows: WindowsState,
    pub settings: SettingsState,
    pub device_controls: DeviceControlsState,
    pub recording_context: RecordingContextState,
    pub preview: PreviewState,
    pub plots: PlotsState,
    pub replay: ReplayState,
    pub shell: ShellState,
    pub clock: f64,
    pub last_submitted_frame_sequence: Option<u64>,
    pub last_replay_ready_generation: Option<u64>,
    pub last_replay_lvdt_dropped_batches: u64,
    pub hot_pixel_requested_generation: u64,
    pub agent_bridge_attempt: Option<std::path::PathBuf>,
    pub voice_listener_enabled: Option<bool>,
    pub live_lvdt_samples: VecDeque<LvdtObservation>,
    pub needle_lvdt_gate: LvdtRequestGate,
    pub last_needle_lvdt_channel: native_instruments::ScopeChannel,
    pub live_lvdt_attempted_generation: Option<u64>,
    pub live_lvdt_failed_generation: Option<u64>,
}

impl AppState {
    pub fn setup(&mut self, waker: Waker) {
        self.base.setup(waker);
        self.windows.primary_ready = true;
        if !cfg!(test)
            && !headless_runtime_active()
            && let Err(error) = self.base.bridge.start_camera_discovery()
        {
            self.shell
                .set_status(format!("Camera discovery unavailable: {error}"));
        }
        let mut tx = Tx::default();
        self.base.bridge.poll(0.0, &mut tx);
        self.sync_bridge_state(&mut tx);
        self.base.bridge.poll(0.0, &mut tx);
        self.sync_feature_state();
    }

    pub fn poll(&mut self, clock: f64, tx: &mut Tx) -> bool {
        self.clock = clock;
        let bridge_changed = self.base.poll(clock, tx);
        let synced = self.sync_feature_state();
        let integrated = self.sync_bridge_state(tx);
        let commands = self.execute_pending_commands(tx);
        let shutdown = self.poll_shutdown_action(tx);
        bridge_changed || synced || integrated || commands || shutdown
    }

    pub fn on_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        let shell_handled = shell::on_key(self, event, tx);
        let bridge_handled = if shell_handled {
            false
        } else {
            self.base.on_key(event, tx)
        };
        let commands = self.execute_pending_commands(tx);
        shell_handled || bridge_handled || commands
    }

    fn sync_feature_state(&mut self) -> bool {
        let mut changed = false;
        if let Some(paused) = self.base.bridge.preview_paused()
            && self.preview.is_paused() != paused
        {
            let outcome = if paused {
                self.preview.pause()
            } else {
                self.preview.resume()
            };
            match outcome {
                Ok(_) => changed = true,
                Err(error) => self.preview.latch_error(error),
            }
        }
        let replay_ready = self.base.bridge.replay_ready();
        if self.replay.ready != replay_ready {
            self.replay.ready = replay_ready;
            changed = true;
        }
        let status_line = self.base.bridge.status_line().to_owned();
        if self.shell.status_line != status_line {
            self.shell.status_line = status_line;
            changed = true;
        }
        let revision = self.base.bridge.visible_revision();
        if self.base.revision != revision {
            self.base.revision = revision;
            changed = true;
        }
        changed
    }

    pub fn bridge(&self) -> &ServiceBridge {
        &self.base.bridge
    }

    pub fn bridge_mut(&mut self) -> &mut ServiceBridge {
        &mut self.base.bridge
    }

    pub fn supervisor_snapshot(&self) -> std::sync::Arc<SupervisorSnapshot> {
        self.base.bridge.supervisor_snapshot()
    }

    pub fn preview_paused(&self) -> Option<bool> {
        self.base.bridge.preview_paused()
    }

    pub fn replay_ready(&self) -> bool {
        self.base.bridge.replay_ready()
    }

    pub fn replay_progress(&self) -> Option<&ReplayProgressRecord> {
        self.base.bridge.replay_progress()
    }

    pub fn replay_result(&self) -> Option<&ReplayResultRecord> {
        self.base.bridge.replay_result()
    }

    pub fn status_line(&self) -> &str {
        self.base.bridge.status_line()
    }

    pub fn settings_status(&self) -> &str {
        self.base.bridge.settings_status()
    }

    pub fn start_source(
        &mut self,
        request: SourceLaunchRequest,
        preview_fps: u16,
    ) -> Result<(), BridgeError> {
        self.base.bridge.start_source(request, preview_fps)
    }

    pub fn start_camera(&mut self) -> Result<(), BridgeError> {
        self.base.bridge.start_camera()
    }

    pub fn start_synthetic(&mut self) -> Result<(), BridgeError> {
        self.base.bridge.start_synthetic()
    }

    pub fn start_replay(
        &mut self,
        path: PathBuf,
        playback: ReplayPlaybackOptions,
        preview_fps: u16,
    ) -> Result<(), BridgeError> {
        self.base.bridge.start_replay(path, playback, preview_fps)
    }

    pub fn stop_source(&mut self) -> Result<bool, BridgeError> {
        self.base.bridge.stop_source()
    }

    pub fn reconnect_all_hardware(&mut self) -> Result<u64, BridgeError> {
        self.base.bridge.reconnect_all_hardware()
    }

    pub fn reconnect_piezo(&mut self) -> Result<(), BridgeError> {
        self.base.bridge.reconnect_piezo()
    }

    pub fn pause_preview(&mut self) -> Result<(), BridgeError> {
        self.base.bridge.pause_preview()
    }

    pub fn resume_preview(&mut self) -> Result<(), BridgeError> {
        self.base.bridge.resume_preview()
    }

    pub fn toggle_preview(&mut self) -> Result<(), BridgeError> {
        self.base.bridge.toggle_preview()
    }

    pub fn submit_command(
        &mut self,
        command: app_service_core::ServiceCommand,
        destination: Option<&str>,
    ) -> Result<(), BridgeError> {
        self.base.bridge.submit_command(command, destination)
    }

    pub fn start_recording(&mut self, destination: Option<&str>) -> Result<(), BridgeError> {
        self.base.bridge.start_recording(destination)
    }

    pub fn stop_recording(&mut self) -> Result<(), BridgeError> {
        self.base.bridge.stop_recording()
    }

    pub fn start_rerun_stream(&mut self) -> Result<(), BridgeError> {
        self.base.bridge.start_rerun_stream()
    }

    pub fn stop_rerun_stream(&mut self) -> Result<(), BridgeError> {
        self.base.bridge.stop_rerun_stream()
    }

    pub fn toggle_rerun(&mut self) -> Result<(), BridgeError> {
        self.base.bridge.toggle_rerun()
    }

    pub fn request_replay_analysis(
        &mut self,
        operation: ReplayAnalysisOperation,
    ) -> Result<ReplayRequestId, BridgeError> {
        self.base.bridge.request_replay_analysis(operation)
    }

    pub fn cancel_replay_export(
        &mut self,
        export_request_id: ReplayRequestId,
    ) -> Result<(), BridgeError> {
        self.base.bridge.cancel_replay_export(export_request_id)
    }

    pub fn settings(&self) -> &Settings {
        self.base.bridge.settings()
    }

    pub fn apply_settings(&mut self, commands: Vec<SettingsCommand>) -> Result<(), BridgeError> {
        self.base.bridge.apply_settings(commands)
    }

    pub fn apply_loaded_settings(
        &mut self,
        settings: Settings,
        recovered_corrupt: bool,
    ) -> Result<(), BridgeError> {
        self.base
            .bridge
            .apply_loaded_settings(settings, recovered_corrupt)
    }

    pub fn request_settings_load(&mut self) -> Result<u64, BridgeError> {
        self.base.bridge.request_settings_load()
    }

    pub fn request_save_settings(&mut self) -> Result<u64, BridgeError> {
        self.base.bridge.request_save_settings()
    }

    pub fn set_recording_context(&mut self, context: RecordingContext) -> Result<(), BridgeError> {
        self.base.bridge.set_recording_context(context)
    }

    pub fn start_camera_discovery(&mut self) -> Result<u64, BridgeError> {
        self.base.bridge.start_camera_discovery()
    }

    pub fn cancel_camera_discovery(&mut self) -> bool {
        self.base.bridge.cancel_camera_discovery()
    }

    pub fn begin_camera_auto_connect_attempt(&mut self) -> u64 {
        self.base.bridge.begin_camera_auto_connect_attempt()
    }

    pub fn record_camera_auto_connect_failure(
        &mut self,
        generation: u64,
        clock: f64,
        class: AutoConnectFailureClass,
    ) -> Option<f64> {
        self.base
            .bridge
            .record_camera_auto_connect_failure(generation, clock, class)
    }

    pub fn reset_camera_auto_connect(&mut self) -> bool {
        self.base.bridge.reset_camera_auto_connect()
    }

    pub fn request_manual_camera_connect(
        &mut self,
        selector: Option<CameraSelector>,
    ) -> Result<CameraCandidate, BridgeError> {
        self.base.bridge.request_manual_camera_connect(selector)
    }

    pub fn resolve_camera_ambiguity(
        &mut self,
        generation: u64,
        selector: CameraSelector,
    ) -> Result<CameraCandidate, BridgeError> {
        self.base
            .bridge
            .resolve_camera_ambiguity(generation, selector)
    }

    pub fn set_hardware_observation(
        &mut self,
        observation: HardwareObservation,
    ) -> Result<(), BridgeError> {
        self.base.bridge.set_hardware_observation(observation)
    }

    pub fn set_hardware_presence(
        &mut self,
        domain: HardwareDomain,
        presence: HardwarePresence,
    ) -> Result<(), BridgeError> {
        self.base.bridge.set_hardware_presence(domain, presence)
    }

    pub fn observe_calibration(&mut self, revision: u64) -> Result<(), BridgeError> {
        self.base.bridge.observe_calibration(revision)
    }

    pub fn complete_preparation_step(&mut self, step: PreparationStep) -> Result<(), BridgeError> {
        self.base.bridge.complete_preparation_step(step)
    }

    pub fn fail_preparation_step(
        &mut self,
        step: PreparationStep,
        reason: String,
    ) -> Result<(), BridgeError> {
        self.base.bridge.fail_preparation_step(step, reason)
    }

    pub fn retry_preparation(&mut self) -> Result<(), BridgeError> {
        self.base.bridge.retry_preparation()
    }

    pub fn start_event_job(
        &mut self,
        kind: NativeEventJobKind,
        source: PathBuf,
        destination: Option<PathBuf>,
    ) -> Result<u64, BridgeError> {
        self.base.bridge.start_event_job(kind, source, destination)
    }

    pub fn cancel_event_job(&mut self) -> Result<bool, BridgeError> {
        self.base.bridge.cancel_event_job()
    }

    pub fn event_job_snapshot(&self) -> NativeEventJobSnapshot {
        self.base.bridge.event_job_snapshot()
    }

    pub fn configure_rerun_link(
        &mut self,
        target: Option<RerunLinkTarget>,
    ) -> Result<bool, BridgeError> {
        self.base.bridge.configure_rerun_link(target)
    }

    pub fn submit_rerun_cursor(&mut self, sensor_time_us: u64, playing: bool) -> bool {
        self.base
            .bridge
            .submit_rerun_cursor(sensor_time_us, playing)
    }

    pub fn rerun_link_status(&self) -> LinkStatus {
        self.base.bridge.rerun_link_status()
    }

    pub fn start_agent_bridge(&mut self, socket_path: PathBuf) -> Result<(), BridgeError> {
        self.base.bridge.start_agent_bridge(socket_path)
    }

    pub fn stop_agent_bridge(&mut self) {
        self.base.bridge.stop_agent_bridge();
    }

    pub fn submit_bridge_tool_call(
        &mut self,
        tool: &str,
        destination: Option<&str>,
    ) -> Result<(), BridgeError> {
        self.base.bridge.submit_bridge_tool_call(tool, destination)
    }

    pub fn submit_agent_command(
        &mut self,
        command: app_service_core::ServiceCommand,
        destination: Option<&str>,
    ) -> Result<(), BridgeError> {
        self.base.bridge.submit_agent_command(command, destination)
    }

    pub fn agent_snapshot(&mut self) -> Option<crate::rune_app::bridge::AgentSnapshotEnvelope> {
        self.base.bridge.agent_snapshot()
    }

    pub fn start_voice_listener(&mut self) -> Result<u64, BridgeError> {
        self.base.bridge.start_voice_listener()
    }

    pub fn stop_voice_listener(&mut self) -> Result<bool, BridgeError> {
        self.base.bridge.stop_voice_listener()
    }

    pub fn set_voice_window_active(&mut self, active: bool) -> bool {
        self.base.bridge.set_voice_window_active(active)
    }

    pub fn queue_voice_transcript(&mut self, transcript: String) -> Result<(), BridgeError> {
        self.base.bridge.queue_voice_transcript(transcript)
    }

    pub fn submit_voice_transcript(&mut self, transcript: &str) -> Result<(), BridgeError> {
        self.base.bridge.submit_voice_transcript(transcript)
    }

    pub fn voice_listener_snapshot(&self) -> VoiceListenerSnapshot {
        self.base.bridge.voice_listener_snapshot()
    }

    pub fn request_shutdown(&mut self, intent: ShutdownIntent, clock: f64) -> ShutdownAction {
        self.base.bridge.request_shutdown(intent, clock)
    }

    pub fn poll_shutdown(&mut self, clock: f64) -> ShutdownAction {
        self.base.bridge.poll_shutdown(clock)
    }

    pub fn shutdown_snapshot(&self) -> ShutdownSnapshot {
        self.base.bridge.shutdown_snapshot()
    }

    pub fn shutdown_outcome(&self) -> Option<ShutdownOutcome> {
        self.base.bridge.shutdown_outcome()
    }

    pub fn reopen_after_rejected_shutdown(&mut self) -> bool {
        self.base.bridge.reopen_after_rejected_shutdown()
    }

    pub fn default_preview_fps() -> u16 {
        DEFAULT_PREVIEW_FPS
    }
}

#[cfg(test)]
mod tests {
    use super::AppState;
    use capture_protocol_core::Source;
    use capture_protocol_core::wire;
    use rune::{Key, KeyEvent, Mods, Tx};

    fn available_hardware() -> app_service_core::HardwareObservation {
        app_service_core::HardwareObservation {
            camera: app_service_core::HardwarePresence::Available,
            piezo: app_service_core::HardwarePresence::Available,
            oscilloscope: app_service_core::HardwarePresence::Available,
            waveform_generator: app_service_core::HardwarePresence::Available,
            display: app_service_core::HardwarePresence::Available,
        }
    }

    #[test]
    fn headless_state_preserves_fields_hooks_and_syncs_feature_substates() -> Result<(), String> {
        let mut app = AppState::default();
        assert!(!app.windows.primary_ready);
        assert!(app.shell.status_line.is_empty());
        let waker: rune::Waker = std::sync::Arc::new(|| {});
        app.setup(waker);
        assert!(app.windows.primary_ready);
        assert_eq!(
            app.settings().accumulation_ms,
            app_service_core::DEFAULT_ACCUMULATION_MS
        );
        assert_eq!(app.shell.status_line, "Idle");
        assert_eq!(app.base.revision, app.bridge().visible_revision());
        let mut tx = Tx::default();
        assert!(!app.poll(0.0, &mut tx));
        app.bridge_mut().test_install_supervisor();
        app.bridge_mut()
            .set_hardware_observation(available_hardware())
            .map_err(|error| error.to_string())?;
        app.bridge_mut().test_push_snapshot_with_diagnostics(
            Source::Camera,
            7,
            1,
            false,
            wire::RecordingPhase::Idle,
            false,
            None,
        );
        assert!(app.poll(0.1, &mut tx));
        assert!(!app.preview.is_hidden());
        assert!(!app.preview.is_paused());
        assert!(!app.replay.ready);
        let space = KeyEvent {
            key: Key::Text(" ".to_owned()),
            mods: Mods::NONE,
        };
        assert!(app.on_key(&space, &mut tx));
        assert_eq!(app.bridge_mut().test_take_sent().len(), 1);
        assert!(app.poll(0.2, &mut tx));
        assert_eq!(app.shell.status_line, app.status_line());
        assert_eq!(app.base.revision, app.bridge().visible_revision());
        Ok(())
    }

    #[test]
    fn app_state_delegates_settings_voice_and_shutdown_hooks() -> Result<(), String> {
        let mut app = AppState::default();
        let mut tx = Tx::default();
        app.poll(0.0, &mut tx);
        app.apply_settings(vec![app_service_core::SettingsCommand::SetAccumulationMs(
            75,
        )])
        .map_err(|error| error.to_string())?;
        assert_eq!(app.settings().accumulation_ms, 75);
        assert_eq!(app.base.bridge.settings_status(), "Settings updated.");
        app.submit_voice_transcript("please start recording")
            .map_err(|error| error.to_string())?;
        assert!(
            app.base
                .bridge
                .status_line()
                .contains("Voice input ignored")
        );
        app.bridge_mut().test_install_supervisor();
        app.bridge_mut()
            .set_hardware_observation(available_hardware())
            .map_err(|error| error.to_string())?;
        app.bridge_mut().test_push_snapshot_with_diagnostics(
            Source::Camera,
            8,
            1,
            false,
            wire::RecordingPhase::Idle,
            false,
            None,
        );
        app.poll(0.5, &mut tx);
        let shutdown =
            app.request_shutdown(crate::rune_app::bridge::ShutdownIntent::CloseWindow, 1.0);
        assert_eq!(shutdown, crate::rune_app::bridge::ShutdownAction::Wait);
        assert!(app.bridge().admission_closed());
        app.poll(10.0, &mut tx);
        assert_eq!(app.shutdown_outcome(), None);
        assert!(!app.bridge().admission_closed());
        assert!(app.bridge().status_line().contains("Close cancelled"));
        Ok(())
    }
}
