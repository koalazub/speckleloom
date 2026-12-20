use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use app_service_core::{
    HardwarePresence, Settings as CoreSettings, SettingsCommand as CoreSettingsCommand,
};
use capture_protocol_core::wire;
use rune::Tx;

use crate::rune_app::bridge::{
    BridgePreparationStage, BridgeRecordingPreparation, ReplayPlaybackOptions, ShutdownAction,
    ShutdownIntent, SourceLaunchRequest, SupervisorPhase, VoiceListenerPhase,
};
use crate::rune_app::plots::{
    AppliedWaveform, LVDT_HISTORY_CAPACITY, LvdtLiveStatus, LvdtObservation, NeedleAction,
    NeedleCalibration, NeedleObservation, NeedleSoftLimits,
    WaveformFunction as PlotWaveformFunction, plot_window_seconds,
};
use crate::rune_app::preview::PreviewFrame;
use crate::rune_app::settings::{
    CalibrationChange, Preferences, SettingsCommand as RuneSettingsCommand,
    SettingsGroup as RuneGroup,
};
use crate::rune_app::shell::{
    BenchTargets, CameraHardwareState, CaptureSource, CloseIntent, CloseResult, CommandProblem,
    CommandStateSnapshot, DiagnosticsSnapshot, HardwareSnapshot, InstrumentDisplayState,
    InstrumentSetupState, NotificationFeed, PaintedPreviewFrame as ShellPaintedPreviewFrame,
    PendingLaunch, PiezoPhase, PlaybackShortcut, PreparationStage, RecordingPhase,
    RecordingPreparationState, RenameResult, ReplayCompletion, ReplaySnapshot, RerunPhase,
    ScopeChannel, SessionNotice, SessionPhase, SessionSnapshot, SettingsGroup, SettingsUpdate,
    ShellCommand, ShellPreferences, ShellSnapshot,
};
use crate::rune_app::state::AppState;
use crate::rune_app::windows::{self, AppCommand, WindowSlot};

static USB_EVENTS: OnceLock<Mutex<VecDeque<crate::native_usb::UsbEvent>>> = OnceLock::new();

pub(crate) fn record_usb_event(event: crate::native_usb::UsbEvent) {
    let queue = USB_EVENTS.get_or_init(|| Mutex::new(VecDeque::new()));
    if let Ok(mut queue) = queue.lock() {
        if queue.len() >= 64 {
            queue.pop_front();
        }
        queue.push_back(event);
    }
}

fn take_usb_events() -> Vec<crate::native_usb::UsbEvent> {
    let queue = USB_EVENTS.get_or_init(|| Mutex::new(VecDeque::new()));
    match queue.lock() {
        Ok(mut queue) => queue.drain(..).collect(),
        Err(poisoned) => poisoned.into_inner().drain(..).collect(),
    }
}

fn fail_status(app: &mut AppState, message: String) {
    app.shell.set_status(message);
}

fn map_source(source: capture_protocol_core::Source) -> CaptureSource {
    match source {
        capture_protocol_core::Source::Camera => CaptureSource::Camera,
        capture_protocol_core::Source::Synthetic => CaptureSource::Synthetic,
        capture_protocol_core::Source::Replay => CaptureSource::Replay,
    }
}

fn applied_needle_waveform(preferences: &Preferences) -> AppliedWaveform {
    let wavegen = preferences.bench_preset().wavegen;
    let function = match wavegen.waveform {
        native_instruments::WaveformFunction::Sine => PlotWaveformFunction::Sine,
        native_instruments::WaveformFunction::Square => PlotWaveformFunction::Square,
        native_instruments::WaveformFunction::Ramp => PlotWaveformFunction::Ramp,
        native_instruments::WaveformFunction::Pulse => PlotWaveformFunction::Pulse,
        native_instruments::WaveformFunction::Noise => PlotWaveformFunction::Noise,
        native_instruments::WaveformFunction::Dc => PlotWaveformFunction::Dc,
    };
    AppliedWaveform {
        function,
        frequency_hz: wavegen.frequency_hz,
        amplitude_vpp: wavegen.amplitude_vpp,
        offset_v: wavegen.offset_v,
        phase_deg: wavegen.phase_deg,
    }
}

fn scope_channel_number_to_lvdt(number: u8) -> native_stream_types::LvdtChannel {
    match number {
        1 => native_stream_types::LvdtChannel::One,
        2 => native_stream_types::LvdtChannel::Two,
        3 => native_stream_types::LvdtChannel::Three,
        _ => native_stream_types::LvdtChannel::Four,
    }
}

fn bench_targets_from_preferences(
    preferences: &Preferences,
) -> native_instruments::BenchInstrumentTargets {
    native_instruments::BenchInstrumentTargets::from_sections(
        preferences.auto_setup_bench() && preferences.auto_setup_wavegen(),
        preferences.auto_setup_bench() && preferences.auto_setup_scope(),
    )
}

fn map_bridge_preparation_stage(stage: BridgePreparationStage) -> PreparationStage {
    match stage {
        BridgePreparationStage::CalibratingHotPixels => PreparationStage::CalibratingHotPixels,
        BridgePreparationStage::DarkeningDisplays => PreparationStage::DarkeningDisplays,
        BridgePreparationStage::ArmingBench => PreparationStage::ArmingBench,
    }
}

fn map_bridge_preparation(value: &BridgeRecordingPreparation) -> RecordingPreparationState {
    match value {
        BridgeRecordingPreparation::Idle => RecordingPreparationState::Idle,
        BridgeRecordingPreparation::Active {
            stage,
            destination,
            preset_summary,
        } => RecordingPreparationState::Active {
            stage: map_bridge_preparation_stage(*stage),
            destination: destination.clone(),
            preset_summary: preset_summary.clone(),
        },
        BridgeRecordingPreparation::Failed { stage, message } => {
            RecordingPreparationState::Failed {
                stage: map_bridge_preparation_stage(*stage),
                message: message.clone(),
            }
        }
        BridgeRecordingPreparation::Cancelled { stage, message } => {
            RecordingPreparationState::Cancelled {
                stage: map_bridge_preparation_stage(*stage),
                message: message.clone(),
            }
        }
    }
}

fn map_native_setup_state(
    state: &native_instruments::InstrumentSetupState,
    summary: &str,
) -> InstrumentSetupState {
    match state {
        native_instruments::InstrumentSetupState::Idle => InstrumentSetupState::Idle,
        native_instruments::InstrumentSetupState::Staged { .. } => InstrumentSetupState::Staged {
            summary: if summary.is_empty() {
                "Staged, output off".to_owned()
            } else {
                format!("{summary} · output off")
            },
        },
        native_instruments::InstrumentSetupState::Armed { .. } => InstrumentSetupState::Armed {
            summary: if summary.is_empty() {
                "Armed, output on".to_owned()
            } else {
                format!("{summary} · output on")
            },
        },
        native_instruments::InstrumentSetupState::Unreachable => InstrumentSetupState::Unreachable,
        native_instruments::InstrumentSetupState::Failed {
            message,
            technical_detail,
        } => InstrumentSetupState::Failed {
            message: message.clone(),
            technical_detail: technical_detail.clone(),
        },
    }
}

fn map_native_display_state(
    state: &native_instruments::InstrumentDisplayState,
) -> InstrumentDisplayState {
    match state {
        native_instruments::InstrumentDisplayState::Unknown => InstrumentDisplayState::Unknown,
        native_instruments::InstrumentDisplayState::Unreachable => {
            InstrumentDisplayState::Unreachable
        }
        native_instruments::InstrumentDisplayState::Failed { message } => {
            InstrumentDisplayState::Failed {
                message: message.clone(),
            }
        }
        native_instruments::InstrumentDisplayState::DarkConfirmed => {
            InstrumentDisplayState::DarkConfirmed
        }
        native_instruments::InstrumentDisplayState::BlankedConfirmed => {
            InstrumentDisplayState::BlankedConfirmed
        }
    }
}

fn map_bench_instrument_targets(
    targets: native_instruments::BenchInstrumentTargets,
) -> BenchTargets {
    BenchTargets {
        wavegen: targets.includes_wavegen(),
        scope: targets.includes_scope(),
    }
}

fn map_session_phase(phase: SupervisorPhase) -> SessionPhase {
    match phase {
        SupervisorPhase::Idle => SessionPhase::Idle,
        SupervisorPhase::Starting => SessionPhase::Starting,
        SupervisorPhase::Running => SessionPhase::Running,
        SupervisorPhase::Stopping => SessionPhase::Stopping,
        SupervisorPhase::Completed => SessionPhase::Completed,
        SupervisorPhase::Error => SessionPhase::Failed,
    }
}

fn map_recording_phase(phase: wire::RecordingPhase) -> RecordingPhase {
    match phase {
        wire::RecordingPhase::Idle => RecordingPhase::Idle,
        wire::RecordingPhase::Starting => RecordingPhase::Starting,
        wire::RecordingPhase::Recording => RecordingPhase::Recording,
        wire::RecordingPhase::Flushing => RecordingPhase::Flushing,
        wire::RecordingPhase::Completed => RecordingPhase::Completed,
        wire::RecordingPhase::Failed => RecordingPhase::Failed,
    }
}

fn map_core_recording_phase(phase: &app_service_core::RecordingPhase) -> RecordingPhase {
    match phase {
        app_service_core::RecordingPhase::Idle => RecordingPhase::Idle,
        app_service_core::RecordingPhase::Starting { .. } => RecordingPhase::Starting,
        app_service_core::RecordingPhase::Recording { .. } => RecordingPhase::Recording,
        app_service_core::RecordingPhase::Stopping { .. } => RecordingPhase::Flushing,
        app_service_core::RecordingPhase::Completed { .. } => RecordingPhase::Completed,
        app_service_core::RecordingPhase::Failed(_) => RecordingPhase::Failed,
    }
}

fn map_rerun_phase(phase: Option<wire::VisualizationPhase>) -> RerunPhase {
    match phase {
        Some(wire::VisualizationPhase::Disabled) => RerunPhase::Disabled,
        Some(wire::VisualizationPhase::Connecting) => RerunPhase::Starting,
        Some(wire::VisualizationPhase::Connected) => RerunPhase::Connected,
        Some(wire::VisualizationPhase::Failed) => RerunPhase::Failed,
        None => RerunPhase::Unavailable,
    }
}

fn map_piezo_phase(phase: wire::PiezoPhase) -> PiezoPhase {
    match phase {
        wire::PiezoPhase::Absent => PiezoPhase::Absent,
        wire::PiezoPhase::Connecting => PiezoPhase::Connecting,
        wire::PiezoPhase::Streaming => PiezoPhase::Streaming,
        wire::PiezoPhase::Failed => PiezoPhase::Failed,
    }
}

fn map_diagnostics(diagnostics: &capture_protocol_core::Diagnostics) -> DiagnosticsSnapshot {
    DiagnosticsSnapshot {
        session_generation: Some(diagnostics.session_generation),
        diagnostic_sequence: Some(diagnostics.diagnostic_sequence),
        total_events: diagnostics.acquisition.total_events,
        positive_events: diagnostics.acquisition.positive_events,
        negative_events: diagnostics.acquisition.negative_events,
        total_rate_hz: diagnostics.acquisition.total_rate_hz,
        backlog: diagnostics.acquisition.backlog.map(u64::from),
        dropped_packets: diagnostics.acquisition.dropped_packets,
        delivery_latency_ms: diagnostics.acquisition.delivery_latency_ms,
        recording_phase: diagnostics.recording.phase.map(map_recording_phase),
        recording_bytes_written: diagnostics.recording.bytes_written,
        recording_events_written: diagnostics.recording.events_written,
        recording_triggers_written: diagnostics.recording.triggers_written,
        recording_queue_bytes: diagnostics.recording.queue_bytes,
        recording_finalized: diagnostics.recording.finalized,
        recording_error: diagnostics.recording.error.clone(),
        preview_sequence: diagnostics.preview.sequence,
        preview_fps: diagnostics.preview.fps,
        preview_accumulation_ms: diagnostics.preview.accumulation_ms,
        preview_paused: diagnostics.preview.paused,
        preview_skipped_batches: diagnostics.preview.skipped_batches,
        preview_processing_ms: diagnostics.preview.processing_ms,
        visualization_sampled_events: diagnostics.visualization.sampled_events,
        visualization_skipped_batches: diagnostics.visualization.skipped_batches,
        visualization_queue_bytes: diagnostics.visualization.queue_bytes,
        visualization_error: diagnostics.visualization.error.clone(),
        piezo_phase: diagnostics.piezo.phase.map(map_piezo_phase),
        piezo_port: diagnostics.piezo.port.clone(),
        piezo_message: diagnostics.piezo.message.clone(),
        piezo_samples_received: diagnostics.piezo.samples_received,
    }
}

fn map_completion(reason: Option<crate::rune_app::bridge::CompletionReason>) -> ReplayCompletion {
    match reason {
        Some(crate::rune_app::bridge::CompletionReason::NaturalEnd) => ReplayCompletion::NaturalEnd,
        Some(crate::rune_app::bridge::CompletionReason::OperatorStop) => {
            ReplayCompletion::OperatorStop
        }
        Some(crate::rune_app::bridge::CompletionReason::Failed) | None => ReplayCompletion::Failure,
    }
}

fn shell_preferences_from_settings(
    preferences: &crate::rune_app::settings::Preferences,
) -> ShellPreferences {
    ShellPreferences {
        output_dir: PathBuf::from(preferences.output_dir()),
        fit_to_window: preferences.fit_to_window(),
        developer_mode: preferences.developer_mode(),
        darken_bench_displays: preferences.darken_bench_displays(),
        voice_commands: preferences.voice_commands(),
        auto_setup_bench: preferences.auto_setup_bench(),
        auto_setup_camera_connect: preferences.auto_setup_camera_connect(),
        auto_setup_hot_pixel_calibration: preferences.auto_setup_hot_pixel_calibration(),
        auto_setup_wavegen: preferences.auto_setup_wavegen(),
        auto_setup_scope: preferences.auto_setup_scope(),
        needle_scope_channel: match preferences.needle_scope_channel() {
            native_instruments::ScopeChannel::One => ScopeChannel::One,
            native_instruments::ScopeChannel::Two => ScopeChannel::Two,
            native_instruments::ScopeChannel::Three => ScopeChannel::Three,
            native_instruments::ScopeChannel::Four => ScopeChannel::Four,
        },
    }
}

fn core_settings_diff(current: &CoreSettings, target: &CoreSettings) -> Vec<CoreSettingsCommand> {
    let mut commands = Vec::new();
    if current.output_dir != target.output_dir {
        commands.push(CoreSettingsCommand::SetOutputDir(target.output_dir.clone()));
    }
    if current.accumulation_ms != target.accumulation_ms {
        commands.push(CoreSettingsCommand::SetAccumulationMs(
            target.accumulation_ms,
        ));
    }
    if current.theme != target.theme {
        commands.push(CoreSettingsCommand::SetTheme(target.theme));
    }
    if current.default_source != target.default_source {
        commands.push(CoreSettingsCommand::SetDefaultSource(target.default_source));
    }
    if current.window_size != target.window_size {
        commands.push(CoreSettingsCommand::SetWindowSize(target.window_size));
    }
    if current.voice_commands != target.voice_commands {
        commands.push(CoreSettingsCommand::SetVoiceCommands(target.voice_commands));
    }
    if current.developer_mode != target.developer_mode {
        commands.push(CoreSettingsCommand::SetDeveloperMode(target.developer_mode));
    }
    if current.darken_bench_displays != target.darken_bench_displays {
        commands.push(CoreSettingsCommand::SetDarkenBenchDisplays(
            target.darken_bench_displays,
        ));
    }
    if current.auto_setup_bench != target.auto_setup_bench {
        commands.push(CoreSettingsCommand::SetAutoSetupBench(
            target.auto_setup_bench,
        ));
    }
    if current.auto_setup_camera_connect != target.auto_setup_camera_connect {
        commands.push(CoreSettingsCommand::SetAutoSetupCameraConnect(
            target.auto_setup_camera_connect,
        ));
    }
    if current.auto_setup_hot_pixel_calibration != target.auto_setup_hot_pixel_calibration {
        commands.push(CoreSettingsCommand::SetAutoSetupHotPixelCalibration(
            target.auto_setup_hot_pixel_calibration,
        ));
    }
    if current.auto_setup_wavegen != target.auto_setup_wavegen {
        commands.push(CoreSettingsCommand::SetAutoSetupWavegen(
            target.auto_setup_wavegen,
        ));
    }
    if current.auto_setup_scope != target.auto_setup_scope {
        commands.push(CoreSettingsCommand::SetAutoSetupScope(
            target.auto_setup_scope,
        ));
    }
    if current.playback_shortcuts != target.playback_shortcuts {
        commands.push(CoreSettingsCommand::SetPlaybackShortcuts(Box::new(
            target.playback_shortcuts.clone(),
        )));
    }
    commands
}

fn playback_action_from_shell(
    shortcut: PlaybackShortcut,
) -> crate::playback_shortcuts::PlaybackAction {
    use crate::playback_shortcuts::PlaybackAction;
    match shortcut {
        PlaybackShortcut::TogglePlayback => PlaybackAction::TogglePlayback,
        PlaybackShortcut::SeekBackward => PlaybackAction::SeekBackward,
        PlaybackShortcut::SeekForward => PlaybackAction::SeekForward,
        PlaybackShortcut::SeekBackwardLong => PlaybackAction::SeekBackwardLong,
        PlaybackShortcut::SeekForwardLong => PlaybackAction::SeekForwardLong,
        PlaybackShortcut::StepBackward => PlaybackAction::StepBackward,
        PlaybackShortcut::StepForward => PlaybackAction::StepForward,
        PlaybackShortcut::JumpStart => PlaybackAction::JumpStart,
        PlaybackShortcut::JumpEnd => PlaybackAction::JumpEnd,
        PlaybackShortcut::SpeedDown => PlaybackAction::SpeedDown,
        PlaybackShortcut::SpeedUp => PlaybackAction::SpeedUp,
        PlaybackShortcut::ToggleLoop => PlaybackAction::ToggleLoop,
        PlaybackShortcut::SetInPoint => PlaybackAction::SetInPoint,
        PlaybackShortcut::SetOutPoint => PlaybackAction::SetOutPoint,
        PlaybackShortcut::ClearRange => PlaybackAction::ClearRange,
    }
}

impl AppState {
    pub fn sync_bridge_state(&mut self, tx: &mut Tx) -> bool {
        let mut changed = false;
        if !take_usb_events().is_empty() {
            if let Err(error) = self.base.bridge.start_camera_discovery() {
                self.shell.set_status(format!(
                    "USB topology changed; camera discovery failed: {error}"
                ));
            }
            changed = true;
        }
        changed |= self.drain_settings_effects();
        changed |= self.sync_settings();
        changed |= self.sync_bench_configuration();
        changed |= self.sync_agent_bridge();
        changed |= self.sync_voice_runtime();
        changed |= self.sync_replay_host_context();
        changed |= self.sync_preview_from_supervisor();
        changed |= self.sync_snapshot_into_shell();
        changed |= self.sync_hardware_and_notifications();
        changed |= self.sync_device_controls();
        changed |= self.sync_windows_state();
        changed |= self.drain_replay_events(tx);
        changed |= self.drain_replay_outbox();
        changed |= self.drain_device_commands(tx);
        changed |= self.drain_recording_context_outbox(tx);
        changed |= self.apply_pending_launch(tx);
        changed |= self.sync_preview_evidence();
        changed |= self.sync_replay_needle();
        changed |= self.sync_live_needle();
        let revision = self.base.bridge.visible_revision();
        if self.base.revision != revision {
            self.base.revision = revision;
            changed = true;
        }
        changed
    }

    pub fn execute_pending_commands(&mut self, tx: &mut Tx) -> bool {
        let mut changed = false;
        let window_commands = self.windows.take_commands();
        for command in window_commands {
            changed |= self.execute_window_command(command, tx);
        }
        for _ in 0..8 {
            let commands = self.shell.take_commands();
            if commands.is_empty() {
                break;
            }
            changed = true;
            for command in commands {
                self.execute_shell_command(command, tx);
            }
        }
        changed
    }

    fn apply_settings_command(&mut self, command: RuneSettingsCommand) {
        if let Err(error) = self.settings.apply_command_in_memory(command) {
            self.shell.set_status(error.to_string());
        }
    }

    fn sync_agent_bridge(&mut self) -> bool {
        let developer = self.settings.preferences().developer_mode();
        let desired = crate::agent_bridge::socket_path_from_env().or_else(|| {
            developer.then(|| {
                std::env::temp_dir()
                    .join("prophesee-capture-agent")
                    .join("bridge.sock")
            })
        });
        match desired {
            Some(path) if !self.base.bridge.agent_bridge_active() => {
                if self.agent_bridge_attempt.as_ref() == Some(&path) {
                    return false;
                }
                self.agent_bridge_attempt = Some(path.clone());
                match self.base.bridge.start_agent_bridge(path.clone()) {
                    Ok(()) => {
                        self.shell
                            .set_status(format!("Agent bridge listening on {}", path.display()));
                        true
                    }
                    Err(error) => {
                        self.shell
                            .set_status(format!("Agent bridge unavailable: {error}"));
                        true
                    }
                }
            }
            None if self.base.bridge.agent_bridge_active() => {
                self.base.bridge.stop_agent_bridge();
                self.agent_bridge_attempt = None;
                true
            }
            None => {
                self.agent_bridge_attempt = None;
                false
            }
            Some(_) => false,
        }
    }

    fn sync_voice_runtime(&mut self) -> bool {
        if cfg!(test) || crate::rune_app::state::headless_runtime_active() {
            return false;
        }
        let enabled = self.settings.preferences().voice_commands();
        let triggered = self.voice_listener_enabled != Some(enabled);
        self.voice_listener_enabled = Some(enabled);
        let snapshot = self.base.bridge.voice_listener_snapshot();
        let mut changed = false;
        let should_start = enabled
            && !self.base.bridge.admission_closed()
            && match snapshot.phase {
                VoiceListenerPhase::Stopped => true,
                VoiceListenerPhase::Failed => triggered,
                VoiceListenerPhase::Starting
                | VoiceListenerPhase::Listening
                | VoiceListenerPhase::Paused
                | VoiceListenerPhase::Stopping => false,
            };
        let should_stop = !enabled
            && matches!(
                snapshot.phase,
                VoiceListenerPhase::Starting
                    | VoiceListenerPhase::Listening
                    | VoiceListenerPhase::Paused
            );
        if should_start {
            match self.base.bridge.start_voice_listener() {
                Ok(_) => changed = true,
                Err(error) => {
                    self.shell
                        .set_status(format!("Voice listener unavailable: {error}"));
                    changed = true;
                }
            }
        } else if should_stop {
            match self.base.bridge.stop_voice_listener() {
                Ok(stopped) => changed |= stopped,
                Err(error) => {
                    self.shell
                        .set_status(format!("Voice listener unavailable: {error}"));
                    changed = true;
                }
            }
        }
        changed
    }

    fn display_preview_fps(&self) -> u16 {
        crate::rune_app::platform::max_display_fps()
    }

    fn drain_settings_effects(&mut self) -> bool {
        let Some(effects) = self.settings.take_effects() else {
            return false;
        };
        let target = self.settings.preferences().core_settings().clone();
        let current = self.base.bridge.settings().clone();
        let commands = core_settings_diff(&current, &target);
        let mut changed = false;
        if !commands.is_empty() {
            match self.base.bridge.apply_settings(commands) {
                Ok(()) => changed = true,
                Err(error) => {
                    self.settings
                        .note(format!("Settings change rejected: {error}"));
                    self.shell
                        .set_status(format!("Settings change rejected: {error}"));
                }
            }
        }
        if effects.changed && self.base.bridge.admission_closed() == false {
            if let Err(error) = self.base.bridge.request_save_settings() {
                self.settings
                    .note(format!("Could not save settings: {error}"));
            }
        }
        changed
    }

    fn sync_settings(&mut self) -> bool {
        let shell_preferences = shell_preferences_from_settings(self.settings.preferences());
        if self.shell.preferences != shell_preferences {
            self.shell.preferences = shell_preferences;
            return true;
        }
        false
    }

    fn sync_bench_configuration(&mut self) -> bool {
        let preferences = self.settings.preferences();
        let targets = bench_targets_from_preferences(preferences);
        self.base
            .bridge
            .sync_bench_configuration(targets, preferences.bench_preset())
    }

    fn sync_replay_host_context(&mut self) -> bool {
        let snapshot = self.base.bridge.supervisor_snapshot();
        let service = self.base.bridge.service_state();
        let session_source = map_source(snapshot.source.unwrap_or_else(|| match service.source {
            app_service_core::ServiceSource::Camera => capture_protocol_core::Source::Camera,
            app_service_core::ServiceSource::Synthetic => capture_protocol_core::Source::Synthetic,
            app_service_core::ServiceSource::Replay => capture_protocol_core::Source::Replay,
        }));
        let live_session_active = session_source != CaptureSource::Replay
            && matches!(
                snapshot.phase,
                SupervisorPhase::Starting | SupervisorPhase::Running | SupervisorPhase::Stopping
            );
        let recording_active = service.recording_phase.is_active()
            || service.recording_phase.is_pending()
            || matches!(
                snapshot.recording_phase(),
                Some(
                    wire::RecordingPhase::Starting
                        | wire::RecordingPhase::Recording
                        | wire::RecordingPhase::Flushing
                )
            );
        let live_recording_active = match snapshot.recording_phase() {
            Some(wire::RecordingPhase::Recording) => true,
            Some(
                wire::RecordingPhase::Failed
                | wire::RecordingPhase::Completed
                | wire::RecordingPhase::Idle,
            ) => false,
            _ => service.recording_phase.is_recording(),
        };
        let replay_session_active = session_source == CaptureSource::Replay
            && matches!(
                snapshot.phase,
                SupervisorPhase::Starting | SupervisorPhase::Running
            );
        let replay_completed =
            session_source == CaptureSource::Replay && snapshot.phase == SupervisorPhase::Completed;
        let replay_analysis_error = (session_source == CaptureSource::Replay
            && snapshot.phase == SupervisorPhase::Error)
            .then(|| {
                snapshot
                    .session_errors
                    .first()
                    .map(|record| record.message.clone())
                    .unwrap_or_else(|| snapshot.message.clone())
            });
        let host = crate::replay_analysis::ReplayHostContext {
            source: capture_protocol_core::Source::Camera,
            live_session_active,
            live_recording_active,
            recording_active,
            replay_session_active,
            replay_completed,
            source_generation: snapshot.replay_ready_generation,
            replay_analysis_error,
            export_directory: PathBuf::from(self.settings.preferences().output_dir()),
        };
        let host = crate::replay_analysis::ReplayHostContext {
            source: match session_source {
                CaptureSource::Camera => capture_protocol_core::Source::Camera,
                CaptureSource::Synthetic => capture_protocol_core::Source::Synthetic,
                CaptureSource::Replay => capture_protocol_core::Source::Replay,
            },
            ..host
        };
        let developer_mode = self.settings.preferences().developer_mode();
        let core_shortcuts = self.settings.preferences().playback_shortcuts();
        let shortcuts: crate::playback_shortcuts::PlaybackShortcuts = core_shortcuts.clone().into();
        let changed = self.replay.host_context() != host
            || self.replay.developer_mode != developer_mode
            || self.replay.playback_shortcuts().to_core() != *core_shortcuts;
        self.replay.sync_host_context(host, developer_mode);
        if self.replay.playback_shortcuts() != &shortcuts {
            self.replay.set_playback_shortcuts(shortcuts);
        }
        changed
    }

    fn sync_preview_from_supervisor(&mut self) -> bool {
        let snapshot = self.base.bridge.supervisor_snapshot();
        let Some(frame) = snapshot.latest_frame.as_ref() else {
            return false;
        };
        if self.last_submitted_frame_sequence == Some(frame.sequence) {
            return false;
        }
        match PreviewFrame::from_compact(
            frame.sequence,
            frame.sensor_clock_us,
            frame.pixels.clone(),
            frame.width,
            frame.height,
            frame.width,
            frame.height,
        ) {
            Ok(frame) => {
                if let Err(error) = self.preview.submit_frame(frame) {
                    self.preview.latch_error(error);
                }
            }
            Err(error) => self.preview.latch_error(error.into()),
        }
        self.last_submitted_frame_sequence = Some(frame.sequence);
        true
    }

    fn sync_preview_evidence(&mut self) -> bool {
        let Some(paint) = self.preview.paint_evidence() else {
            return false;
        };
        let mut changed = false;
        if self
            .shell
            .mark_painted_preview_frame(ShellPaintedPreviewFrame {
                sequence: paint.sequence,
                sensor_width: paint.sensor_width,
                sensor_height: paint.sensor_height,
            })
        {
            changed = true;
        }
        if self
            .replay
            .preview_frame_painted(paint.sequence, paint.sensor_clock_us)
        {
            changed = true;
        }
        changed
    }

    fn sync_replay_needle(&mut self) -> bool {
        let mut changed = false;
        let snapshot = self.base.bridge.supervisor_snapshot();
        let replay_source = snapshot.source == Some(capture_protocol_core::Source::Replay);
        let replay_presentation_phase = matches!(
            snapshot.phase,
            SupervisorPhase::Running | SupervisorPhase::Stopping | SupervisorPhase::Completed
        );
        let batches = self.base.bridge.take_replay_lvdt_events();
        let mut replay_inactive_transition = false;
        if !replay_source || !replay_presentation_phase {
            replay_inactive_transition = self.plots.replay_lvdt.reset_inactive();
            changed |= replay_inactive_transition;
        } else {
            if snapshot.phase == SupervisorPhase::Running {
                changed |= self.plots.replay_lvdt.mark_waiting();
            }
            if snapshot.replay_lvdt_dropped_batches != self.last_replay_lvdt_dropped_batches {
                let increased =
                    snapshot.replay_lvdt_dropped_batches > self.last_replay_lvdt_dropped_batches;
                self.last_replay_lvdt_dropped_batches = snapshot.replay_lvdt_dropped_batches;
                if increased && snapshot.phase != SupervisorPhase::Completed {
                    changed |= self.plots.replay_lvdt.mark_overflowed();
                }
            }
            for batch in batches {
                changed |= self.plots.replay_lvdt.ingest_batch(batch);
            }
        }
        let cursor_us = if replay_source && replay_presentation_phase {
            self.replay
                .displayed_cursor_us()
                .or_else(|| {
                    self.preview
                        .paint_evidence()
                        .map(|evidence| evidence.sensor_clock_us)
                })
                .or_else(|| {
                    snapshot
                        .latest_frame
                        .as_ref()
                        .map(|frame| frame.sensor_clock_us)
                })
        } else {
            None
        };
        changed |= self.plots.replay_lvdt.set_cursor(cursor_us);

        let preferences = self.settings.preferences();
        let configured_scope_channel = preferences.needle_scope_channel();
        let configured_channel = scope_channel_number_to_lvdt(configured_scope_channel.number());
        let waveform = applied_needle_waveform(preferences);
        let timebase_s_per_div = preferences.bench_preset().scope.timebase_scale_s_per_div;
        let window_seconds = plot_window_seconds(&waveform, Some(timebase_s_per_div));
        let soft_limits = preferences.needle_soft_limits();
        let saved_calibration =
            preferences
                .needle_calibration()
                .map(|calibration| NeedleCalibration {
                    zero_voltage_v: calibration.zero_voltage_v,
                    volts_per_mm: calibration.volts_per_mm,
                    calibrated_unix_ms: calibration.calibrated_unix_ms,
                });
        let selected_channel = configured_scope_channel.number().saturating_sub(1);
        let recording_channel = self.plots.replay_lvdt.channel();
        let calibration_mismatch = replay_source
            && recording_channel.is_some_and(|recording| recording != configured_channel);
        let effective_calibration = if calibration_mismatch {
            None
        } else {
            saved_calibration
        };
        changed |= self
            .plots
            .needle
            .apply(NeedleAction::SetCalibration(effective_calibration));
        changed |= self.plots.needle.set_soft_limits(NeedleSoftLimits {
            min_mm: soft_limits.min_mm,
            max_mm: soft_limits.max_mm,
        });
        changed |= self.plots.needle.set_waveform(waveform);
        changed |= self.plots.needle.set_window_seconds(window_seconds);
        if self.plots.selected_channel != selected_channel {
            self.plots.selected_channel = selected_channel;
            changed = true;
        }
        if (replay_source && replay_presentation_phase) || replay_inactive_transition {
            let observation = self.plots.replay_lvdt.observation(
                self.plots.needle.calibration.as_ref(),
                self.plots.needle.window_seconds,
            );
            changed |= self.plots.needle.apply_replay_lvdt(&observation);
        }
        changed
    }

    fn sync_live_needle(&mut self) -> bool {
        let snapshot = self.base.bridge.supervisor_snapshot();
        let live_camera = snapshot.source == Some(capture_protocol_core::Source::Camera)
            && matches!(
                snapshot.phase,
                SupervisorPhase::Starting | SupervisorPhase::Running
            );
        let needle_visible = self
            .shell
            .active_centre_panes()
            .contains(crate::rune_app::shell::CentrePaneKind::Needle);
        let active = live_camera && needle_visible;
        let selected_channel = self.settings.preferences().needle_scope_channel();
        let mut changed = false;
        if self.last_needle_lvdt_channel != selected_channel {
            self.last_needle_lvdt_channel = selected_channel;
            self.needle_lvdt_gate.reset_for_channel_change();
            self.live_lvdt_samples.clear();
            self.live_lvdt_attempted_generation = None;
            self.live_lvdt_failed_generation = None;
            changed = true;
        }
        let update = self.base.bridge.bench_update().clone();
        let reading = update.lvdt.clone();
        if self.needle_lvdt_gate.observe(&reading, active) {
            changed = true;
        }
        if !active {
            return changed;
        }
        let channel_matches = update.lvdt_channel == selected_channel;
        let reading_status = if !channel_matches {
            LvdtLiveStatus::Unknown
        } else {
            match &reading {
                native_instruments::LvdtReading::Measured { mean_voltage_v, .. }
                    if mean_voltage_v.is_finite() =>
                {
                    LvdtLiveStatus::Measured
                }
                native_instruments::LvdtReading::Measured { .. }
                | native_instruments::LvdtReading::Failed { .. } => LvdtLiveStatus::Failed,
                native_instruments::LvdtReading::Unknown => LvdtLiveStatus::Unknown,
            }
        };
        let (live_voltage_v, live_peak_to_peak_v, live_captured_unix_ms) = if channel_matches {
            match &reading {
                native_instruments::LvdtReading::Measured {
                    mean_voltage_v,
                    peak_to_peak_voltage_v,
                    measured_unix_ms,
                } => (
                    Some(*mean_voltage_v).filter(|value| value.is_finite()),
                    peak_to_peak_voltage_v.filter(|value| value.is_finite() && *value >= 0.0),
                    *measured_unix_ms,
                ),
                native_instruments::LvdtReading::Failed { .. }
                | native_instruments::LvdtReading::Unknown => (None, None, 0),
            }
        } else {
            self.live_lvdt_samples.clear();
            (None, None, 0)
        };
        if channel_matches
            && let native_instruments::LvdtReading::Measured {
                mean_voltage_v,
                peak_to_peak_voltage_v,
                measured_unix_ms,
            } = &reading
            && mean_voltage_v.is_finite()
            && !self
                .live_lvdt_samples
                .back()
                .is_some_and(|last| last.measured_unix_ms == *measured_unix_ms)
        {
            if self.live_lvdt_samples.len() >= LVDT_HISTORY_CAPACITY {
                self.live_lvdt_samples.pop_front();
            }
            self.live_lvdt_samples.push_back(LvdtObservation {
                measured_unix_ms: *measured_unix_ms,
                mean_voltage_v: *mean_voltage_v,
                peak_to_peak_voltage_v: peak_to_peak_voltage_v
                    .filter(|value| value.is_finite() && *value >= 0.0),
            });
            changed = true;
        }
        let scope_half_travel_mm = self
            .plots
            .needle
            .calibration
            .as_ref()
            .and_then(|calibration| {
                let snapshot = update.scope_snapshot.as_ref()?;
                let readback = crate::needle_model::ScopeReadback::from_snapshot(snapshot);
                let scale = readback.ch4_scale_v_per_div?;
                let volts_per_mm = calibration.volts_per_mm.abs();
                if !volts_per_mm.is_finite() || volts_per_mm <= 0.0 {
                    return None;
                }
                let half =
                    scale * crate::needle_model::SCOPE_VERTICAL_DIVISIONS / 2.0 / volts_per_mm;
                (half.is_finite() && half > 0.0).then_some(half)
            });
        let now_unix_ms = if update.updated_unix_ms > 0 {
            update.updated_unix_ms
        } else {
            live_captured_unix_ms
        };
        let observation = NeedleObservation {
            live_voltage_v,
            live_peak_to_peak_v,
            live_captured_unix_ms,
            live_status: reading_status,
            scope_half_travel_mm,
            samples: self.live_lvdt_samples.iter().copied().collect(),
            now_unix_ms,
            window_ms: self.plots.needle.window_seconds * 1_000.0,
            phase: self.plots.needle.phase,
        };
        changed |= self.plots.needle.observe(&observation);
        let setup_generation = update.setup_generation;
        let reading_failed = reading_status == LvdtLiveStatus::Failed;
        if reading_failed {
            if self.live_lvdt_attempted_generation == Some(setup_generation) {
                if self.live_lvdt_failed_generation != Some(setup_generation) {
                    self.live_lvdt_failed_generation = Some(setup_generation);
                }
                return changed;
            }
            if self.live_lvdt_failed_generation == Some(setup_generation) {
                return changed;
            }
        }
        let scope_ready = matches!(
            update.scope_setup,
            native_instruments::InstrumentSetupState::Staged { .. }
                | native_instruments::InstrumentSetupState::Armed { .. }
        );
        let signature = crate::needle_model::BenchRequestSignature::from_update_for_channel(
            &update,
            selected_channel,
        );
        if scope_ready
            && self
                .needle_lvdt_gate
                .should_request(update.updated_unix_ms, &signature)
        {
            let (request_ok, result) = match self.base.bridge.measure_bench_lvdt(selected_channel) {
                Ok(()) => (true, Ok(())),
                Err(error) => (
                    false,
                    Err(crate::needle_model::LvdtRequestError::rejected(
                        error.to_string(),
                    )),
                ),
            };
            self.needle_lvdt_gate
                .mark_requested(update.updated_unix_ms, signature, result);
            if request_ok {
                self.live_lvdt_attempted_generation = Some(setup_generation);
                self.live_lvdt_failed_generation = None;
            }
            changed = true;
        }
        changed
    }

    fn sync_snapshot_into_shell(&mut self) -> bool {
        let snapshot = self.base.bridge.supervisor_snapshot();
        let service = self.base.bridge.service_state();
        let revision = self.base.bridge.visible_revision();
        let source = snapshot.source.map(map_source);
        let mut session_snapshot = SessionSnapshot {
            generation: snapshot.session_generation,
            phase: map_session_phase(snapshot.phase),
            source,
            camera_ready: snapshot.camera_ready,
            message: snapshot.message.clone(),
            retryable: snapshot.phase == SupervisorPhase::Error,
        };
        if snapshot.phase == SupervisorPhase::Completed && snapshot.completion_reason.is_some() {
            session_snapshot.phase = SessionPhase::Completed;
        }
        let loaded_path = self
            .base
            .bridge
            .replay_source_path()
            .or_else(|| self.shell.replay.loaded_path.clone());
        let completion = if source == Some(CaptureSource::Replay)
            && matches!(
                snapshot.phase,
                SupervisorPhase::Completed | SupervisorPhase::Error
            ) {
            Some(map_completion(snapshot.completion_reason))
        } else {
            None
        };
        let replay_snapshot = ReplaySnapshot {
            loaded_path: loaded_path.clone(),
            looping: self.shell.replay.looping,
            completion,
        };
        let session_error = if snapshot.phase == SupervisorPhase::Error {
            let mut notice = SessionNotice::from_message(snapshot.message.clone());
            if let Some(record) = snapshot.session_errors.first() {
                notice.detail = format!("{}: {}", record.category, record.message);
            }
            if source == Some(CaptureSource::Camera) {
                notice.camera_unavailable = true;
            }
            Some(notice)
        } else {
            None
        };
        let shell_snapshot = ShellSnapshot {
            revision,
            session: session_snapshot,
            replay: replay_snapshot,
            diagnostics: snapshot
                .diagnostics
                .as_ref()
                .map(|diagnostics| map_diagnostics(diagnostics)),
            status_message: Some(self.base.bridge.status_line().to_owned()),
            session_error,
            recording_context_summary: None,
            suggested_recording_name: None,
        };
        let mut changed = self.shell.sync_snapshot(shell_snapshot);
        let recording_phase = snapshot
            .diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.recording.phase)
            .map(map_recording_phase)
            .or_else(|| Some(map_core_recording_phase(&service.recording_phase)));
        let recording_path = snapshot
            .diagnostics
            .as_ref()
            .and_then(|diagnostics| {
                diagnostics.recording.path.as_deref().or(diagnostics
                    .recording
                    .raw_evidence
                    .path
                    .as_deref())
            })
            .map(PathBuf::from);
        let recording_message = snapshot
            .diagnostics
            .as_ref()
            .and_then(|diagnostics| diagnostics.recording.error.clone());
        let problem = self.command_problem_from_notices();
        let preview_paused = snapshot
            .diagnostics
            .as_ref()
            .map(|diagnostics| diagnostics.preview.paused);
        let command_snapshot = CommandStateSnapshot {
            revision,
            recording_phase,
            recording_path,
            recording_pending: service.recording_phase.is_pending()
                || matches!(
                    recording_phase,
                    Some(RecordingPhase::Starting | RecordingPhase::Flushing)
                ),
            recording_retryable: snapshot
                .diagnostics
                .as_ref()
                .map_or(true, |diagnostics| diagnostics.recording.retry_allowed()),
            recording_message,
            preview_paused,
            preview_pending: service.preview_pending,
            rerun_phase: map_rerun_phase(snapshot.visualization_phase()),
            rerun_pending: service.rerun_pending,
            preparation: map_bridge_preparation(self.base.bridge.bench_preparation()),
            calibration: self.shell.calibration.clone(),
            problem,
            status_message: Some(self.base.bridge.status_line().to_owned()),
        };
        changed |= self.shell.sync_command_state(command_snapshot);
        changed
    }

    fn command_problem_from_notices(&self) -> Option<CommandProblem> {
        self.base
            .bridge
            .notices()
            .active()
            .into_iter()
            .find_map(|record| {
                if !record.severity.is_problem() {
                    return None;
                }
                let severity = match record.severity {
                    app_service_core::NoticeSeverity::Progress => {
                        crate::rune_app::shell::NoticeSeverity::Progress
                    }
                    app_service_core::NoticeSeverity::Warning => {
                        crate::rune_app::shell::NoticeSeverity::Warning
                    }
                    app_service_core::NoticeSeverity::Failure => {
                        crate::rune_app::shell::NoticeSeverity::Failure
                    }
                };
                let topic = match record.key.topic {
                    app_service_core::NoticeTopic::Preview => {
                        crate::rune_app::shell::NoticeTopic::Preview
                    }
                    app_service_core::NoticeTopic::Recording => {
                        crate::rune_app::shell::NoticeTopic::Recording
                    }
                    app_service_core::NoticeTopic::Rerun => {
                        crate::rune_app::shell::NoticeTopic::Rerun
                    }
                    app_service_core::NoticeTopic::Session => {
                        crate::rune_app::shell::NoticeTopic::Session
                    }
                };
                Some(CommandProblem {
                    severity,
                    topic,
                    message: record
                        .detail
                        .clone()
                        .unwrap_or_else(|| record.key.message.clone()),
                })
            })
    }

    fn sync_hardware_and_notifications(&mut self) -> bool {
        let snapshot = self.base.bridge.supervisor_snapshot();
        let discovery = self.base.bridge.discovery_snapshot();
        let observation = self.base.bridge.hardware_observation();
        let existing = self.shell.hardware.clone();
        let (camera_hardware, camera_label, camera_detail) = match &discovery.status {
            crate::rune_app::bridge::CameraDiscoveryStatus::Unknown => {
                (CameraHardwareState::Unknown, String::new(), String::new())
            }
            crate::rune_app::bridge::CameraDiscoveryStatus::Searching => (
                CameraHardwareState::Searching,
                String::new(),
                "Searching for supported event cameras.".to_owned(),
            ),
            crate::rune_app::bridge::CameraDiscoveryStatus::Detected(candidates) => {
                let supported = candidates.iter().find(|candidate| candidate.supported);
                if let Some(candidate) = supported {
                    (
                        CameraHardwareState::Detected,
                        candidate.display_name.clone(),
                        candidate
                            .serial
                            .clone()
                            .unwrap_or_else(|| "Camera detected on USB.".to_owned()),
                    )
                } else {
                    (
                        CameraHardwareState::Unsupported,
                        candidates
                            .first()
                            .map(|candidate| candidate.display_name.clone())
                            .unwrap_or_default(),
                        "Detected cameras are not supported.".to_owned(),
                    )
                }
            }
            crate::rune_app::bridge::CameraDiscoveryStatus::NotFound => (
                CameraHardwareState::NotFound,
                String::new(),
                "No supported camera detected.".to_owned(),
            ),
            crate::rune_app::bridge::CameraDiscoveryStatus::Failed(message) => {
                (CameraHardwareState::Failed, String::new(), message.clone())
            }
        };
        let diagnostics = snapshot.diagnostics.as_ref();
        let piezo_phase = diagnostics
            .and_then(|diagnostics| diagnostics.piezo.phase)
            .map(map_piezo_phase)
            .or(if snapshot.piezo_available {
                Some(PiezoPhase::Streaming)
            } else {
                None
            });
        let setup_from_presence = |presence: HardwarePresence| match presence {
            HardwarePresence::Available => InstrumentSetupState::Idle,
            HardwarePresence::Absent => InstrumentSetupState::Unreachable,
            HardwarePresence::Ambiguous => InstrumentSetupState::Failed {
                message: "Multiple USB devices matched.".to_owned(),
                technical_detail: String::new(),
            },
            HardwarePresence::Unknown => InstrumentSetupState::Unknown,
        };
        let bench_targets = self.base.bridge.bench_targets();
        let targets = map_bench_instrument_targets(bench_targets);
        let active_preset = self.base.bridge.bench_active_preset();
        let wavegen_summary = if targets.wavegen {
            active_preset.wavegen.summary()
        } else {
            String::new()
        };
        let scope_summary = if targets.scope {
            active_preset.scope.summary()
        } else {
            String::new()
        };
        let bench_updated = self.base.bridge.bench_update();
        let using_bench = bench_updated.updated_unix_ms != 0;
        let applying = self
            .base
            .bridge
            .bench_applying_targets()
            .map(map_bench_instrument_targets);
        let (
            wavegen_setup,
            scope_setup,
            wavegen_display,
            scope_display,
            applying,
            wavegen_output_on,
        ) = if using_bench {
            (
                map_native_setup_state(&bench_updated.wavegen_setup, &wavegen_summary),
                map_native_setup_state(&bench_updated.scope_setup, &scope_summary),
                map_native_display_state(&bench_updated.wavegen_display),
                map_native_display_state(&bench_updated.scope_display),
                applying,
                self.base.bridge.bench_output_on(),
            )
        } else {
            (
                if observation.waveform_generator == HardwarePresence::Unknown {
                    existing.wavegen_setup
                } else {
                    setup_from_presence(observation.waveform_generator)
                },
                if observation.oscilloscope == HardwarePresence::Unknown {
                    existing.scope_setup
                } else {
                    setup_from_presence(observation.oscilloscope)
                },
                existing.wavegen_display,
                existing.scope_display,
                existing.applying,
                existing.wavegen_output_on,
            )
        };
        let hardware = HardwareSnapshot {
            camera_hardware,
            camera_label,
            camera_detail,
            piezo_phase,
            piezo_port: diagnostics.and_then(|diagnostics| diagnostics.piezo.port.clone()),
            piezo_message: diagnostics.and_then(|diagnostics| diagnostics.piezo.message.clone()),
            piezo_samples_received: diagnostics
                .and_then(|diagnostics| diagnostics.piezo.samples_received),
            wavegen_setup,
            scope_setup,
            wavegen_display,
            scope_display,
            targets,
            darken_displays: self.settings.preferences().darken_bench_displays(),
            wavegen_summary,
            scope_summary,
            applying,
            wavegen_output_on,
        };
        let mut changed = self.shell.sync_hardware(hardware.clone());
        let command_problem = self
            .command_problem_from_notices()
            .or_else(|| self.shell.notifications.command_problem.clone());
        let preview_failure = self.preview.last_error().map(|error| error.to_string());
        let settings_warning = self
            .settings
            .recovery()
            .warning()
            .map(str::to_owned)
            .or_else(|| {
                let status = self.base.bridge.settings_status();
                (status.contains("Could not")
                    || status.contains("recovered")
                    || status.contains("rejected"))
                .then(|| status.to_owned())
            });
        let feed = NotificationFeed {
            command_problem,
            preview_failure,
            bench_alert: crate::rune_app::shell::bench_instrument_alert(&hardware),
            piezo_alert: crate::rune_app::shell::piezo_contact_alert(&hardware),
            settings_warning,
        };
        changed |= self.shell.sync_notifications(feed);
        changed
    }

    fn sync_device_controls(&mut self) -> bool {
        let snapshot = self.base.bridge.supervisor_snapshot();
        let observation = crate::rune_app::device_controls::DeviceObservation {
            source: snapshot.source,
            phase: match snapshot.phase {
                SupervisorPhase::Idle => crate::rune_app::device_controls::RunPhase::Idle,
                SupervisorPhase::Starting => crate::rune_app::device_controls::RunPhase::Starting,
                SupervisorPhase::Running => crate::rune_app::device_controls::RunPhase::Running,
                SupervisorPhase::Stopping => crate::rune_app::device_controls::RunPhase::Stopping,
                SupervisorPhase::Completed => crate::rune_app::device_controls::RunPhase::Completed,
                SupervisorPhase::Error => crate::rune_app::device_controls::RunPhase::Error,
            },
            camera_ready: snapshot.camera_ready,
            recording_phase: snapshot.recording_phase(),
            pending_camera_reopen: false,
            pending_configuration_request: None,
            configuration_state: snapshot
                .configuration_state
                .as_ref()
                .map(|state| state.as_ref().clone()),
            acknowledged_configuration: snapshot
                .configuration_state
                .as_ref()
                .and_then(|state| state.applied.clone()),
            configuration_error: snapshot
                .configuration_state
                .as_ref()
                .and_then(|state| state.error.clone()),
            device_capabilities: snapshot
                .device_capabilities
                .as_ref()
                .map(|capabilities| capabilities.as_ref().clone()),
            hot_pixel: crate::rune_app::device_controls::HotPixelObservation {
                lifecycle: crate::rune_app::device_controls::HotPixelBaselineLifecycle::Idle,
                latest_report: snapshot.hot_pixel_report.clone(),
                requested_generation: self.hot_pixel_requested_generation,
            },
        };
        if self.device_controls.observation == observation {
            return false;
        }
        self.device_controls.sync_from_observation(observation);
        true
    }

    fn sync_windows_state(&mut self) -> bool {
        let mut changed = false;
        let recording_gate = match self.shell.recording.phase {
            Some(crate::rune_app::shell::RecordingPhase::Starting) => {
                crate::rune_app::windows::RecordingGatePhase::Starting
            }
            Some(crate::rune_app::shell::RecordingPhase::Recording) => {
                crate::rune_app::windows::RecordingGatePhase::Recording
            }
            Some(crate::rune_app::shell::RecordingPhase::Flushing) => {
                crate::rune_app::windows::RecordingGatePhase::Stopping
            }
            Some(
                crate::rune_app::shell::RecordingPhase::Idle
                | crate::rune_app::shell::RecordingPhase::Completed
                | crate::rune_app::shell::RecordingPhase::Failed,
            )
            | None => crate::rune_app::windows::RecordingGatePhase::Idle,
        };
        if self.windows.gate.recording_phase() != recording_gate {
            self.windows.set_recording_phase(recording_gate);
            changed = true;
        }
        let open_recording_enabled =
            !self.shell.recording_active() && !self.shell.close.blocks_actions();
        let rerun = if self.shell.rerun_available() {
            crate::rune_app::menus::RerunAvailability::Available
        } else {
            crate::rune_app::menus::RerunAvailability::Unavailable
        };
        let preview_toggle = match self.shell.preview {
            crate::rune_app::shell::PreviewState::Running => {
                crate::rune_app::menus::PreviewToggle::Pause
            }
            crate::rune_app::shell::PreviewState::Paused => {
                crate::rune_app::menus::PreviewToggle::Resume
            }
            crate::rune_app::shell::PreviewState::Unavailable => {
                crate::rune_app::menus::PreviewToggle::Unavailable
            }
        };
        let preview_visible = !self.shell.focus_view
            || self.shell.centre_view != crate::rune_app::shell::CentreView::Events;
        let preview_focus_visible = self.shell.focus_view;
        let command_palette_visible = self.shell.palette.open;
        let settings_open = self.windows.is_surface_open(WindowSlot::Settings);
        let camera_controls_open = self.windows.is_surface_open(WindowSlot::CameraControls);
        let recording_context_open = self.windows.is_surface_open(WindowSlot::RecordingContext);
        let about_open = self.windows.is_surface_open(WindowSlot::About);
        let menu = self.windows.menu_state_mut();
        macro_rules! assign {
            ($field:ident, $value:expr) => {
                if menu.$field != $value {
                    menu.$field = $value;
                    changed = true;
                }
            };
        }
        assign!(open_recording_enabled, open_recording_enabled);
        assign!(open_rerun, rerun);
        assign!(preview_toggle, preview_toggle);
        assign!(preview_visible, preview_visible);
        assign!(preview_focus_visible, preview_focus_visible);
        assign!(command_palette_visible, command_palette_visible);
        assign!(settings_open, settings_open);
        assign!(camera_controls_open, camera_controls_open);
        assign!(recording_context_open, recording_context_open);
        assign!(about_open, about_open);
        changed
    }

    fn drain_replay_events(&mut self, _tx: &mut Tx) -> bool {
        let mut changed = false;
        let events = self.base.bridge.take_replay_frontend_events();
        for event in events {
            changed = true;
            match event {
                crate::rune_app::bridge::ReplayFrontendEvent::Ready(ready) => {
                    if self.last_replay_ready_generation != Some(ready.generation.0) {
                        self.last_replay_ready_generation = Some(ready.generation.0);
                        match self
                            .replay
                            .accept_timeline(ready.generation, ready.snapshot)
                        {
                            Ok(accepted) => changed |= accepted,
                            Err(error) => {
                                self.replay.message = Some(error.user_message());
                            }
                        }
                    }
                }
                crate::rune_app::bridge::ReplayFrontendEvent::Progress(event) => {
                    changed |= self.replay.intake_progress(event);
                }
                crate::rune_app::bridge::ReplayFrontendEvent::Result(result) => {
                    let sequence = self
                        .preview
                        .paint_evidence()
                        .map(|evidence| evidence.sequence);
                    changed |= self.replay.intake_result(result, sequence);
                }
            }
        }
        let now = std::time::Instant::now();
        if self
            .replay
            .request_deadline()
            .is_some_and(|deadline| deadline <= now)
        {
            changed |= self.replay.expire_request_at(now);
        }
        changed
    }

    fn drain_replay_outbox(&mut self) -> bool {
        let mut changed = false;
        for request in self.replay.take_outbound_requests() {
            changed = true;
            match self.base.bridge.submit_replay_request(&request) {
                Ok(()) => {
                    self.replay
                        .mark_dispatched(request.generation, request.request_id);
                }
                Err(error) => {
                    self.replay.reject_queued_request(
                        request.generation,
                        request.request_id,
                        error.to_string(),
                    );
                }
            }
        }
        for cancellation in self.replay.take_outbound_export_cancels() {
            changed = true;
            if let Err(error) = self.base.bridge.cancel_replay_export_wire(&cancellation) {
                self.replay.intake_export_cancel_failed(
                    cancellation.generation,
                    cancellation.export_request_id,
                    error.to_string(),
                );
            }
        }
        changed
    }

    fn drain_device_commands(&mut self, tx: &mut Tx) -> bool {
        let mut changed = false;
        for command in self.device_controls.take_pending_commands() {
            changed = true;
            match command {
                crate::rune_app::device_controls::DeviceControlsCommand::SubmitConfiguration(
                    submission,
                ) => {
                    let expected = submission.expected;
                    let encoded = match submission.kind {
                        crate::rune_app::device_controls::ConfigurationSubmissionKind::ReopenCamera => {
                            capture_protocol_core::configuration::encode_camera_reconnect_request(
                                &submission.state,
                            )
                        }
                        _ => capture_protocol_core::configuration::encode_configuration_state(
                            &submission.state,
                        ),
                    };
                    let outcome = match encoded {
                        Ok(packet) => self.base.bridge.submit_raw_worker_command(packet),
                        Err(error) => {
                            let message = error.to_string();
                            if let Err(rejection) = self
                                .device_controls
                                .reject_configuration_request(expected, message.clone())
                            {
                                self.device_controls.message = rejection.to_string();
                            }
                            self.device_controls.message = message;
                            continue;
                        }
                    };
                    if let Err(error) = outcome {
                        let message = error.to_string();
                        if let Err(rejection) = self
                            .device_controls
                            .reject_configuration_request(expected, message.clone())
                        {
                            self.device_controls.message = rejection.to_string();
                        }
                        self.device_controls.message = message;
                    }
                }
                crate::rune_app::device_controls::DeviceControlsCommand::StartHotPixelBaseline {
                    generation,
                } => {
                    match capture_protocol_core::encode_hot_pixel_baseline_command(
                        capture_protocol_core::CommandKind::StartHotPixelBaseline,
                        generation,
                    ) {
                        Ok(packet) => match self.base.bridge.submit_raw_worker_command(packet) {
                            Ok(()) => {
                                self.hot_pixel_requested_generation =
                                    self.hot_pixel_requested_generation.max(generation);
                            }
                            Err(error) => {
                                self.device_controls.message = error.to_string();
                            }
                        },
                        Err(error) => {
                            self.device_controls.message = error.to_string();
                        }
                    }
                }
                crate::rune_app::device_controls::DeviceControlsCommand::StopHotPixelBaseline {
                    generation,
                } => {
                    match capture_protocol_core::encode_hot_pixel_baseline_command(
                        capture_protocol_core::CommandKind::StopHotPixelBaseline,
                        generation,
                    ) {
                        Ok(packet) => {
                            if let Err(error) =
                                self.base.bridge.submit_raw_worker_command(packet)
                            {
                                self.device_controls.message = error.to_string();
                            }
                        }
                        Err(error) => {
                            self.device_controls.message = error.to_string();
                        }
                    }
                }
                crate::rune_app::device_controls::DeviceControlsCommand::StartCalibratedRecording {
                    plan,
                } => {
                    self.device_controls.message = format!(
                        "Hot-pixel calibration is not connected to the Rune capture worker yet ({}).",
                        plan.destination
                    );
                }
                crate::rune_app::device_controls::DeviceControlsCommand::CancelCalibratedRecording => {
                    self.device_controls.message = "Calibration cancelled.".to_owned();
                }
                crate::rune_app::device_controls::DeviceControlsCommand::CopyText {
                    label,
                    text,
                } => {
                    tx.copy(text);
                    self.device_controls.last_copied = Some(label.clone());
                    self.device_controls.copy_label = Some(label);
                }
            }
        }
        changed
    }

    fn drain_recording_context_outbox(&mut self, tx: &mut Tx) -> bool {
        let mut changed = false;
        for request in self.recording_context.take_save_requests() {
            changed = true;
            match self.base.bridge.set_recording_context(request.clone()) {
                Ok(()) => self.recording_context.commit_saved_context(request),
                Err(error) => self.recording_context.fail_save(error),
            }
        }
        for copy in self.recording_context.take_copy_outbox() {
            changed = true;
            tx.copy(copy.text);
        }
        changed
    }

    fn apply_pending_launch(&mut self, tx: &mut Tx) -> bool {
        if self.shell.pending_launch.is_none() {
            return false;
        }
        let snapshot = self.base.bridge.supervisor_snapshot();
        match snapshot.phase {
            SupervisorPhase::Starting | SupervisorPhase::Running => {
                match self.base.bridge.stop_source() {
                    Ok(true) => return true,
                    Ok(false) => return false,
                    Err(error) => {
                        self.shell.pending_launch = None;
                        self.shell.set_status(error.to_string());
                        return true;
                    }
                }
            }
            SupervisorPhase::Stopping => return false,
            SupervisorPhase::Idle | SupervisorPhase::Completed | SupervisorPhase::Error => {}
        }
        let Some(pending) = self.shell.take_pending_launch() else {
            return false;
        };
        match pending {
            PendingLaunch::Replay(request) => {
                let playback = ReplayPlaybackOptions {
                    start_us: None,
                    end_us_exclusive: None,
                    looping: self.shell.replay.looping,
                };
                match self.base.bridge.start_replay(
                    request.path,
                    playback,
                    self.display_preview_fps(),
                ) {
                    Ok(()) => {
                        let shortcuts = self
                            .settings
                            .preferences()
                            .playback_shortcuts()
                            .clone()
                            .into();
                        self.replay = crate::rune_app::replay::ReplayState::default();
                        self.replay.set_playback_shortcuts(shortcuts);
                    }
                    Err(error) => {
                        self.shell.set_status(error.to_string());
                    }
                }
            }
            PendingLaunch::Source(source) => {
                let request = match source {
                    CaptureSource::Camera => SourceLaunchRequest::Camera,
                    CaptureSource::Synthetic => SourceLaunchRequest::Synthetic,
                    CaptureSource::Replay => {
                        if let Some(path) = self.shell.replay.loaded_path.clone() {
                            SourceLaunchRequest::Replay {
                                path,
                                playback: ReplayPlaybackOptions {
                                    looping: self.shell.replay.looping,
                                    ..Default::default()
                                },
                            }
                        } else {
                            crate::rune_app::dialogs::open_recording_dialog(self, tx);
                            return true;
                        }
                    }
                };
                if let Err(error) = self
                    .base
                    .bridge
                    .start_source(request, self.display_preview_fps())
                {
                    self.shell.set_status(error.to_string());
                }
            }
            PendingLaunch::ConnectCamera => {
                if let Err(error) = self.base.bridge.start_camera() {
                    self.shell.set_status(error.to_string());
                }
            }
        }
        true
    }

    fn execute_window_command(&mut self, command: AppCommand, tx: &mut Tx) -> bool {
        match command {
            AppCommand::OpenRecording => {
                crate::rune_app::dialogs::open_recording_dialog(self, tx);
            }
            AppCommand::OpenRerun => {
                if let Err(error) = self.base.bridge.toggle_rerun() {
                    self.shell.set_status(error.to_string());
                }
            }
            AppCommand::OpenOutputFolder => {
                let path = PathBuf::from(self.settings.preferences().output_dir());
                if let Err(error) = crate::rune_app::platform::open_path(tx, &path) {
                    self.shell
                        .set_status(format!("Could not open recordings folder: {error}"));
                }
            }
            AppCommand::CopyDiagnostics => {
                tx.copy(self.shell.technical_diagnostics_text());
            }
            AppCommand::ToggleCommandPalette => {
                if self.shell.palette.open {
                    self.shell.palette.close();
                } else {
                    self.shell.palette.open();
                }
            }
            AppCommand::ToggleEventView => {
                self.shell.toggle_focus_view();
            }
            AppCommand::TogglePreview => {
                self.shell.request_toggle_preview();
            }
            AppCommand::FitPreview => {
                self.shell.fit_preview();
            }
            AppCommand::ZoomInPreview => {
                self.preview.zoom_by(1.25);
            }
            AppCommand::ZoomOutPreview => {
                self.preview.zoom_by(0.8);
            }
            AppCommand::OpenFiles(request) => {
                for path in request.paths {
                    let extension = path
                        .extension()
                        .and_then(|extension| extension.to_str())
                        .map(|extension| extension.to_ascii_lowercase());
                    match extension.as_deref() {
                        Some("mcap" | "evt3") => self.shell.open_recording_file(path),
                        _ => self
                            .shell
                            .set_status(format!("Unsupported recording file: {}", path.display())),
                    }
                }
            }
            AppCommand::OpenProvenancePath(path) => {
                let cancelled = AtomicBool::new(false);
                match crate::rune_app::recording_context::load_provenance(&path, &cancelled) {
                    Ok(provenance) => {
                        self.recording_context.open_inspector(provenance);
                        windows::open_surface(self, tx, WindowSlot::RecordingContext);
                    }
                    Err(error) => {
                        self.shell
                            .set_status(format!("Could not inspect recording: {error}"));
                    }
                }
            }
            AppCommand::SaveRecordingTo(path) => {
                self.shell.pending_recording_path = Some(path);
            }
            AppCommand::SelectOutputFolder(path) => {
                self.apply_settings_command(RuneSettingsCommand::SetOutputDir(path));
            }
            AppCommand::ClipboardText(_) => {}
        }
        true
    }

    fn execute_shell_command(&mut self, command: ShellCommand, tx: &mut Tx) {
        match command {
            ShellCommand::SwitchSource { source } => {
                if self.shell.session.is_active() && source != self.shell.session_source() {
                    if let Err(error) = self.base.bridge.stop_source() {
                        fail_status(self, error.to_string());
                    }
                }
            }
            ShellCommand::ConnectCamera => {
                if self.shell.session.is_active() {
                    if let Err(error) = self.base.bridge.stop_source() {
                        fail_status(self, error.to_string());
                    }
                } else if let Err(error) = self.base.bridge.start_camera() {
                    fail_status(self, error.to_string());
                }
            }
            ShellCommand::StartSession { source } => {
                self.shell.pending_launch = None;
                let request = match source {
                    CaptureSource::Camera => SourceLaunchRequest::Camera,
                    CaptureSource::Synthetic => SourceLaunchRequest::Synthetic,
                    CaptureSource::Replay => {
                        if let Some(path) = self.shell.replay.loaded_path.clone() {
                            SourceLaunchRequest::Replay {
                                path,
                                playback: ReplayPlaybackOptions {
                                    looping: self.shell.replay.looping,
                                    ..Default::default()
                                },
                            }
                        } else {
                            crate::rune_app::dialogs::open_recording_dialog(self, tx);
                            return;
                        }
                    }
                };
                if let Err(error) = self
                    .base
                    .bridge
                    .start_source(request, self.display_preview_fps())
                {
                    fail_status(self, error.to_string());
                }
            }
            ShellCommand::StopSession => {
                if let Err(error) = self.base.bridge.stop_source() {
                    fail_status(self, error.to_string());
                }
            }
            ShellCommand::StartRecording { destination } => {
                let target = destination.map(|path| path.to_string_lossy().into_owned());
                if let Err(error) = self.base.bridge.start_recording(target.as_deref()) {
                    fail_status(self, error.to_string());
                }
            }
            ShellCommand::StopRecording => {
                if let Err(error) = self.base.bridge.stop_recording() {
                    fail_status(self, error.to_string());
                }
            }
            ShellCommand::CalibrateAndRecord => {
                fail_status(
                    self,
                    "Hot-pixel calibration is not connected to the Rune capture worker yet."
                        .to_owned(),
                );
            }
            ShellCommand::CancelCalibration => {
                self.shell
                    .set_status("No calibration preparation is active.");
            }
            ShellCommand::CancelRecordingPreparation => {
                match self.base.bridge.cancel_bench_preparation() {
                    Ok(true) => {}
                    Ok(false) => self
                        .shell
                        .set_status("No bench recording preparation is active."),
                    Err(error) => fail_status(self, error.to_string()),
                }
            }
            ShellCommand::TogglePreview => {
                if let Err(error) = self.base.bridge.toggle_preview() {
                    fail_status(self, error.to_string());
                }
            }
            ShellCommand::SetPreviewPaused { paused } => {
                let result = if paused {
                    self.base.bridge.pause_preview()
                } else {
                    self.base.bridge.resume_preview()
                };
                if let Err(error) = result {
                    fail_status(self, error.to_string());
                }
            }
            ShellCommand::ReconnectAll => {
                if let Err(error) = self.base.bridge.reconnect_all_hardware() {
                    fail_status(self, error.to_string());
                }
            }
            ShellCommand::ReconnectPiezo => {
                if let Err(error) = self.base.bridge.reconnect_piezo() {
                    fail_status(self, error.to_string());
                }
            }
            ShellCommand::RecheckBenchUsb => {
                if let Err(error) = self.base.bridge.recheck_bench_usb() {
                    fail_status(self, error.to_string());
                }
            }
            ShellCommand::ApplyWavegenSettings => {
                if let Err(error) = self
                    .base
                    .bridge
                    .apply_bench_targets(native_instruments::BenchInstrumentTargets::WavegenOnly)
                {
                    fail_status(self, error.to_string());
                }
            }
            ShellCommand::ApplyScopeSettings => {
                if let Err(error) = self
                    .base
                    .bridge
                    .apply_bench_targets(native_instruments::BenchInstrumentTargets::ScopeOnly)
                {
                    fail_status(self, error.to_string());
                }
            }
            ShellCommand::OpenRecording => {
                crate::rune_app::dialogs::open_recording_dialog(self, tx);
            }
            ShellCommand::ApplyPendingLaunch => {
                self.apply_pending_launch(tx);
            }
            ShellCommand::InspectRecording => {
                crate::rune_app::dialogs::inspect_provenance_dialog(self, tx);
            }
            ShellCommand::OpenOutputFolder => {
                let path = PathBuf::from(self.settings.preferences().output_dir());
                if let Err(error) = crate::rune_app::platform::open_path(tx, &path) {
                    fail_status(self, format!("Could not open recordings folder: {error}"));
                }
            }
            ShellCommand::ChooseOutputFolder => {
                crate::rune_app::dialogs::choose_output_folder_dialog(self, tx);
            }
            ShellCommand::ToggleRerun => {
                if let Err(error) = self.base.bridge.toggle_rerun() {
                    fail_status(self, error.to_string());
                }
            }
            ShellCommand::ToggleReplayLoop => {
                let enabled = self.shell.replay.looping;
                match self.replay.request_set_playback_loop(enabled) {
                    Ok(_) => {
                        self.base.bridge.refresh_visible_after_input();
                    }
                    Err(error) => self.shell.set_status(error.user_message()),
                }
            }
            ShellCommand::ReplayFromStart => {
                let Some(path) = self.shell.replay.loaded_path.clone() else {
                    self.shell.set_status("No recording is loaded.".to_owned());
                    return;
                };
                let playback = ReplayPlaybackOptions {
                    start_us: None,
                    end_us_exclusive: None,
                    looping: self.shell.replay.looping,
                };
                if let Err(error) =
                    self.base
                        .bridge
                        .start_replay(path, playback, self.display_preview_fps())
                {
                    self.shell.set_status(error.to_string());
                }
            }
            ShellCommand::ReplayPlaybackShortcut { shortcut } => {
                let action = playback_action_from_shell(shortcut);
                self.replay.activate_playback_shortcut(action);
            }
            ShellCommand::RenameRecording {
                target,
                destination,
            } => {
                self.execute_rename(target, destination);
            }
            ShellCommand::SaveSettings { change } => {
                self.apply_shell_settings_update(change);
            }
            ShellCommand::OpenSettings { group } => {
                if let Some(group) = group {
                    let mapped = match group {
                        SettingsGroup::Startup => RuneGroup::Startup,
                        SettingsGroup::Recordings => RuneGroup::Recordings,
                        SettingsGroup::Preview => RuneGroup::Preview,
                        SettingsGroup::PlaybackShortcuts => RuneGroup::PlaybackShortcuts,
                        SettingsGroup::BenchInstruments => RuneGroup::BenchInstruments,
                        SettingsGroup::Developer => RuneGroup::Developer,
                    };
                    self.settings.highlight_group(mapped);
                }
                windows::open_surface(self, tx, WindowSlot::Settings);
            }
            ShellCommand::OpenCameraControls => {
                windows::open_surface(self, tx, WindowSlot::CameraControls);
            }
            ShellCommand::OpenRecordingContext => {
                self.recording_context
                    .open_editor(self.base.bridge.recording_context().clone());
                windows::open_surface(self, tx, WindowSlot::RecordingContext);
            }
            ShellCommand::OpenAbout => {
                windows::open_surface(self, tx, WindowSlot::About);
            }
            ShellCommand::SaveNeedleCalibration => {
                let now_ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
                    .unwrap_or(0);
                match self.plots.needle.draft_calibration(now_ms) {
                    Ok(calibration) => {
                        let calibration = crate::rune_app::settings::NeedleCalibration {
                            zero_voltage_v: calibration.zero_voltage_v,
                            volts_per_mm: calibration.volts_per_mm,
                            calibrated_unix_ms: calibration.calibrated_unix_ms,
                            provenance: "LVDT draft calibration from the needle plot.".to_owned(),
                        };
                        self.apply_settings_command(RuneSettingsCommand::SetNeedleCalibration(
                            CalibrationChange::Set(calibration),
                        ));
                    }
                    Err(error) => {
                        fail_status(self, error.to_string());
                    }
                }
            }
            ShellCommand::ClearNeedleCalibration => {
                self.apply_settings_command(RuneSettingsCommand::SetNeedleCalibration(
                    CalibrationChange::Clear,
                ));
            }
            ShellCommand::SetNeedleScopeChannel { channel } => {
                let mapped = match channel {
                    ScopeChannel::One => native_instruments::ScopeChannel::One,
                    ScopeChannel::Two => native_instruments::ScopeChannel::Two,
                    ScopeChannel::Three => native_instruments::ScopeChannel::Three,
                    ScopeChannel::Four => native_instruments::ScopeChannel::Four,
                };
                self.apply_settings_command(RuneSettingsCommand::SetNeedleScopeChannel(mapped));
            }
            ShellCommand::ToggleVoiceCommands { enabled } => {
                self.apply_settings_command(RuneSettingsCommand::SetVoiceCommands(enabled));
            }
            ShellCommand::FitPreview => {
                self.preview.set_fit(true);
            }
            ShellCommand::RequestClose { intent } => {
                let shutdown_intent = match intent {
                    CloseIntent::Window => ShutdownIntent::CloseWindow,
                    CloseIntent::Application => ShutdownIntent::QuitApplication,
                };
                let action = self
                    .base
                    .bridge
                    .request_shutdown(shutdown_intent, self.clock);
                self.handle_shutdown_action(action, tx);
            }
        }
    }

    fn execute_rename(
        &mut self,
        target: crate::rune_app::shell::RecordingRenameTarget,
        destination: PathBuf,
    ) {
        if target == crate::rune_app::shell::RecordingRenameTarget::NextRecording {
            self.shell.pending_recording_path = Some(destination);
            return;
        }
        let Some(current) = self.shell.replay.loaded_path.clone() else {
            self.shell.apply_rename_result(RenameResult::Rejected {
                message: "No recording is loaded.".to_owned(),
            });
            return;
        };
        if destination.exists() {
            self.shell.apply_rename_result(RenameResult::Rejected {
                message: format!(
                    "A file already exists at {}. Choose another name.",
                    destination.display()
                ),
            });
            return;
        }
        let raw_current = current.with_extension("evt3");
        let raw_destination = destination.with_extension("evt3");
        let mut errors = Vec::new();
        if raw_current.is_file()
            && let Err(error) = std::fs::rename(&raw_current, &raw_destination)
        {
            errors.push(format!("raw evidence: {error}"));
        }
        if let Err(error) = std::fs::rename(&current, &destination) {
            errors.push(format!("MCAP: {error}"));
        }
        if !errors.is_empty() {
            self.shell.apply_rename_result(RenameResult::Rejected {
                message: format!(
                    "The recording was partly renamed: {}. Check both names before continuing.",
                    errors.join(". ")
                ),
            });
            return;
        }
        self.shell
            .apply_rename_result(RenameResult::Applied { destination });
    }

    fn apply_shell_settings_update(&mut self, change: SettingsUpdate) {
        let mut commands = Vec::new();
        if let Some(value) = change.darken_bench_displays {
            commands.push(RuneSettingsCommand::SetDarkenBenchDisplays(value));
        }
        if let Some(value) = change.auto_setup_bench {
            commands.push(RuneSettingsCommand::SetAutoSetupBench(value));
        }
        if let Some(value) = change.auto_setup_camera_connect {
            commands.push(RuneSettingsCommand::SetAutoSetupCameraConnect(value));
        }
        if let Some(value) = change.auto_setup_hot_pixel_calibration {
            commands.push(RuneSettingsCommand::SetAutoSetupHotPixelCalibration(value));
        }
        if let Some(value) = change.auto_setup_wavegen {
            commands.push(RuneSettingsCommand::SetAutoSetupWavegen(value));
        }
        if let Some(value) = change.auto_setup_scope {
            commands.push(RuneSettingsCommand::SetAutoSetupScope(value));
        }
        if let Some(value) = change.fit_to_window {
            commands.push(RuneSettingsCommand::SetFitToWindow(value));
        }
        if let Some(path) = change.output_dir {
            commands.push(RuneSettingsCommand::SetOutputDir(path));
        }
        if commands.is_empty() {
            return;
        }
        if let Err(error) = self.settings.apply_commands_in_memory(&commands) {
            self.shell.set_status(error.to_string());
        }
    }

    fn handle_shutdown_action(&mut self, action: ShutdownAction, tx: &mut Tx) {
        match action {
            ShutdownAction::Approved => {
                let intent = self.shell.close.intent();
                let _ = self.shell.apply_close_result(match intent {
                    Some(CloseIntent::Window) => CloseResult::Closed(CloseIntent::Window),
                    Some(CloseIntent::Application) => CloseResult::Closed(CloseIntent::Application),
                    None => CloseResult::Closed(CloseIntent::Window),
                });
                match intent {
                    Some(CloseIntent::Application) => tx.quit(),
                    _ => tx.close_window(),
                }
            }
            ShutdownAction::Rejected(reason) => {
                let _ = self.shell.apply_close_result(CloseResult::Rejected {
                    reason: format!("Close cancelled: {}.", reason.label()),
                });
            }
            ShutdownAction::None | ShutdownAction::Wait => {}
        }
    }

    pub fn poll_shutdown_action(&mut self, tx: &mut Tx) -> bool {
        let action = self.base.bridge.poll_shutdown(self.clock);
        match action {
            ShutdownAction::Approved | ShutdownAction::Rejected(_) => {
                self.handle_shutdown_action(action, tx);
                true
            }
            ShutdownAction::None | ShutdownAction::Wait => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use capture_protocol_core::{
        ReplayLvdtBatch, ReplayLvdtStatus as WireReplayLvdtStatus, Source,
    };
    use native_stream_types::{LvdtChannel, LvdtReplaySample};
    use std::sync::Arc;

    use crate::rune_app::bridge::{PreviewFrameHandle, SupervisorSnapshot};
    use crate::rune_app::plots::ReplayLvdtStatus as PlotReplayLvdtStatus;
    use crate::rune_app::settings::{
        CalibrationChange, NeedleCalibration as SavedNeedleCalibration,
        NeedleSoftLimits as SavedNeedleSoftLimits, SettingsCommand,
    };
    use native_instruments::ScopeChannel as SavedScopeChannel;

    fn replay_snapshot(
        phase: SupervisorPhase,
        source: Source,
        cursor_us: u64,
    ) -> SupervisorSnapshot {
        SupervisorSnapshot {
            phase,
            source: Some(source),
            session_generation: 3,
            latest_frame: Some(Arc::new(PreviewFrameHandle {
                sequence: 1,
                sensor_clock_us: cursor_us,
                width: 4,
                height: 4,
                positive_count: 0,
                negative_count: 0,
                pixels: Arc::from(vec![0_u8; 16]),
            })),
            ..SupervisorSnapshot::default()
        }
    }

    fn replay_batch(channel: Option<LvdtChannel>, samples: &[(u64, f64)]) -> ReplayLvdtBatch {
        ReplayLvdtBatch {
            generation: 42,
            sequence: 1,
            reset: true,
            status: WireReplayLvdtStatus::Aligned,
            channel,
            samples: samples
                .iter()
                .map(|&(sensor_time_us, voltage_v)| LvdtReplaySample {
                    sensor_time_us,
                    voltage_v,
                })
                .collect(),
        }
    }

    #[test]
    fn replay_needle_tracks_lvdt_samples_with_settings_calibration() -> Result<(), String> {
        let mut app = AppState::default();
        app.settings
            .apply_command_in_memory(SettingsCommand::SetNeedleCalibration(
                CalibrationChange::Set(SavedNeedleCalibration {
                    zero_voltage_v: 0.0,
                    volts_per_mm: 1.0,
                    calibrated_unix_ms: 1_000,
                    provenance: "fixture".to_owned(),
                }),
            ))
            .map_err(|error| error.to_string())?;
        app.settings
            .apply_command_in_memory(SettingsCommand::SetNeedleSoftLimits(
                SavedNeedleSoftLimits {
                    min_mm: -1.0,
                    max_mm: 1.0,
                },
            ))
            .map_err(|error| error.to_string())?;
        app.settings
            .apply_command_in_memory(SettingsCommand::SetNeedleScopeChannel(
                SavedScopeChannel::Three,
            ))
            .map_err(|error| error.to_string())?;
        app.base.bridge.test_install_supervisor();
        app.base.bridge.test_push_snapshot(replay_snapshot(
            SupervisorPhase::Running,
            Source::Replay,
            1_500_000,
        ));
        app.base.bridge.test_push_replay_lvdt_batch(replay_batch(
            Some(LvdtChannel::Three),
            &[(1_000_000, -0.5), (1_500_000, 0.25)],
        ));
        assert!(app.sync_replay_needle());
        assert_eq!(
            app.plots.needle.replay_lvdt_status,
            PlotReplayLvdtStatus::Aligned
        );
        assert_eq!(
            app.plots.needle.replay_lvdt_channel,
            Some(LvdtChannel::Three)
        );
        assert_eq!(app.plots.needle.replay_cursor_us, Some(1_500_000));
        assert!(matches!(
            app.plots.needle.motion,
            crate::rune_app::plots::NeedleMotion::ReplayMeasuredLvdt {
                position_mm,
                ..
            } if (position_mm - 0.25).abs() < 1e-9
        ));
        assert_eq!(app.plots.needle.trace.len(), 2);
        assert!(!app.sync_replay_needle());

        app.settings
            .apply_command_in_memory(SettingsCommand::SetNeedleScopeChannel(
                SavedScopeChannel::Four,
            ))
            .map_err(|error| error.to_string())?;
        assert!(app.sync_replay_needle());
        assert!(matches!(
            app.plots.needle.motion,
            crate::rune_app::plots::NeedleMotion::Uncalibrated {
                raw_mean_voltage_v: Some(value)
            } if (value - 0.25).abs() < 1e-12
        ));
        assert!(app.plots.needle.calibration.is_none());
        assert_eq!(app.plots.needle.trace.len(), 2);

        app.base.bridge.test_push_snapshot(replay_snapshot(
            SupervisorPhase::Running,
            Source::Camera,
            1_500_000,
        ));
        assert!(app.sync_replay_needle());
        assert_eq!(
            app.plots.needle.replay_lvdt_status,
            PlotReplayLvdtStatus::Inactive
        );
        assert!(app.plots.needle.trace.is_empty());
        assert_eq!(
            app.plots.needle.motion,
            crate::rune_app::plots::NeedleMotion::Unavailable
        );
        Ok(())
    }
}
