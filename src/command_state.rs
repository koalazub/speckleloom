use crate::{
    capture_protocol,
    capture_protocol::Source,
    process_supervisor::{Phase, Snapshot},
};

#[derive(Clone, Debug, Default)]
pub struct CommandState {
    source: Option<Source>,
    generation: Option<u64>,
    last_phase: Option<Phase>,
    preview_paused: Option<bool>,
    recording_phase: Option<capture_protocol::wire::RecordingPhase>,
    recording_path: Option<String>,
    rerun_phase: Option<capture_protocol::wire::VisualizationPhase>,
    pending_preview: Option<bool>,
    pending_recording: Option<PendingRecording>,
    pending_rerun: Option<bool>,
    message: Option<String>,
    critical_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PendingRecording {
    Start { path: String },
    Stop { path: String },
}

impl CommandState {
    pub fn begin_source(&mut self, source: Source) {
        self.reset(Some(source), None);
    }

    pub fn source_generation(&self) -> Option<u64> {
        self.generation
    }

    pub fn preview_paused(&self) -> Option<bool> {
        self.preview_paused
    }

    pub fn recording_phase(&self) -> Option<capture_protocol::wire::RecordingPhase> {
        self.recording_phase
    }

    pub fn recording_path(&self) -> Option<&str> {
        self.recording_path.as_deref()
    }

    #[cfg(test)]
    pub fn rerun_phase(&self) -> Option<capture_protocol::wire::VisualizationPhase> {
        self.rerun_phase
    }

    pub fn preview_pending(&self) -> bool {
        self.pending_preview.is_some()
    }

    pub fn recording_pending(&self) -> bool {
        self.pending_recording.is_some()
    }

    pub fn rerun_pending(&self) -> bool {
        self.pending_rerun.is_some()
    }

    pub fn message(&self) -> Option<&str> {
        self.critical_error.as_deref().or(self.message.as_deref())
    }

    pub fn has_error(&self) -> bool {
        self.critical_error.is_some()
            || self
                .message
                .as_deref()
                .is_some_and(|message| message.contains("rejected") || message.contains("failed"))
    }

    pub fn preview_label(&self) -> &'static str {
        match self.pending_preview {
            Some(true) => "Pausing preview…",
            Some(false) => "Resuming preview…",
            None => match self.preview_paused {
                Some(true) => "Resume preview",
                Some(false) => "Pause preview",
                None => "Preview state unknown",
            },
        }
    }

    pub fn recording_label(&self) -> &'static str {
        match self.pending_recording.as_ref() {
            Some(PendingRecording::Start { .. }) => "Starting recording…",
            Some(PendingRecording::Stop { .. }) => "Finalizing recording…",
            None => match self.recording_phase {
                Some(capture_protocol::wire::RecordingPhase::Starting) => "Recording is starting…",
                Some(capture_protocol::wire::RecordingPhase::Recording) => "Stop recording",
                Some(capture_protocol::wire::RecordingPhase::Flushing) => "Finalizing recording…",
                Some(capture_protocol::wire::RecordingPhase::Failed) => "Recording failed",
                Some(capture_protocol::wire::RecordingPhase::Idle)
                | Some(capture_protocol::wire::RecordingPhase::Completed) => "Start recording",
                None => "Recording state unknown",
                Some(_) => "Recording state unknown",
            },
        }
    }

    pub fn recording_active(&self) -> Option<bool> {
        self.recording_phase.map(|phase| {
            matches!(
                phase,
                capture_protocol::wire::RecordingPhase::Starting
                    | capture_protocol::wire::RecordingPhase::Recording
                    | capture_protocol::wire::RecordingPhase::Flushing
            )
        })
    }

    pub fn recording_can_start(&self) -> bool {
        !self.recording_pending()
            && matches!(
                self.recording_phase,
                Some(capture_protocol::wire::RecordingPhase::Idle)
                    | Some(capture_protocol::wire::RecordingPhase::Completed)
                    | Some(capture_protocol::wire::RecordingPhase::Failed)
            )
    }

    pub fn recording_can_stop(&self) -> bool {
        !self.recording_pending()
            && self.recording_phase == Some(capture_protocol::wire::RecordingPhase::Recording)
    }

    pub fn preview_action_available(&self) -> bool {
        self.preview_paused.is_some() && !self.preview_pending()
    }

    pub fn rerun_action_available(&self) -> bool {
        self.rerun_command_target().is_some()
    }

    pub fn rerun_command_target(&self) -> Option<(capture_protocol::UiCommand, bool)> {
        use capture_protocol::{UiCommand, wire::VisualizationPhase};
        if self.rerun_pending() {
            return None;
        }
        match self.rerun_phase {
            Some(VisualizationPhase::Disabled | VisualizationPhase::Failed) => {
                Some((UiCommand::EnableRerun, true))
            }
            Some(VisualizationPhase::Connecting | VisualizationPhase::Connected) => {
                Some((UiCommand::DisableRerun, false))
            }
            _ => None,
        }
    }

    pub fn rerun_label(&self) -> &'static str {
        match self.pending_rerun {
            Some(true) => "Rerun stream request pending…",
            Some(false) => "Cancelling Rerun stream…",
            None => match self.rerun_phase {
                Some(capture_protocol::wire::VisualizationPhase::Connected) => "Stop Rerun stream",
                Some(capture_protocol::wire::VisualizationPhase::Disabled) => "Start Rerun stream",
                Some(capture_protocol::wire::VisualizationPhase::Connecting) => {
                    "Cancel unconfirmed Rerun stream"
                }
                Some(capture_protocol::wire::VisualizationPhase::Failed) => "Retry Rerun stream",
                None => "Rerun state unknown",
                Some(_) => "Rerun state unknown",
            },
        }
    }

    pub fn request_preview(&mut self, paused: bool) {
        self.pending_preview = Some(paused);
        self.message = Some(if paused {
            "Pause preview queued; waiting for preview diagnostics.".into()
        } else {
            "Resume preview queued; waiting for preview diagnostics.".into()
        });
    }

    pub fn reject_preview(&mut self, error: &str) {
        self.pending_preview = None;
        self.message = Some(format!(
            "Preview command rejected: {error}; applied state unchanged."
        ));
    }

    pub fn request_recording_start(&mut self, path: String) {
        self.pending_recording = Some(PendingRecording::Start { path });
        self.message = Some("Recording start queued; waiting for worker diagnostics.".into());
    }

    pub fn request_recording_stop(&mut self, path: String) {
        self.pending_recording = Some(PendingRecording::Stop { path });
        self.message = Some("Recording stop queued; waiting for finalization diagnostics.".into());
    }

    pub fn reject_recording(&mut self, error: &str) {
        self.pending_recording = None;
        self.message = Some(format!(
            "Recording command rejected: {error}; applied state unchanged."
        ));
    }

    pub fn request_rerun(&mut self, connected: bool) {
        self.pending_rerun = Some(connected);
        self.message = Some(if connected {
            "Rerun stream request queued; viewer connection is unconfirmed.".into()
        } else {
            "Rerun stream cancellation queued; waiting for disable diagnostics.".into()
        });
    }

    pub fn reject_rerun(&mut self, error: &str) {
        self.pending_rerun = None;
        self.message = Some(format!(
            "Rerun command rejected: {error}; applied state unchanged."
        ));
    }

    pub fn reconcile(&mut self, snapshot: &Snapshot) {
        let incoming_generation = snapshot
            .configuration_state
            .as_ref()
            .map(|state| state.session_generation);
        let source_changed = snapshot.source.is_some() && snapshot.source != self.source;
        if incoming_generation
            .zip(self.generation)
            .is_some_and(|(incoming, current)| incoming < current)
        {
            return;
        }
        let restarted_without_generation = self.generation.is_some()
            && incoming_generation.is_none()
            && snapshot.diagnostics.is_none()
            && matches!(snapshot.phase, Phase::Starting | Phase::Running);
        if source_changed || restarted_without_generation {
            self.reset(snapshot.source, incoming_generation);
        } else if snapshot.phase == Phase::Starting && self.last_phase != Some(Phase::Starting) {
            self.reset(snapshot.source.or(self.source), incoming_generation);
        } else if let Some(generation) = incoming_generation {
            if self.generation.is_some_and(|current| current != generation) {
                self.reset(snapshot.source.or(self.source), Some(generation));
            } else {
                self.generation = Some(generation);
            }
        }
        self.source = snapshot.source.or(self.source);
        self.last_phase = Some(snapshot.phase.clone());

        if snapshot.session_errors.is_empty() && snapshot.phase == Phase::Error {
            self.latch_critical(&snapshot.message);
        }
        self.reconcile_delivery_failure(&snapshot.message);
        let Some(diagnostics) = snapshot.diagnostics.as_ref() else {
            self.resolve_pending_on_terminal(snapshot);
            return;
        };

        let recording = &diagnostics.recording;
        if let Some(phase) = recording.phase {
            self.recording_phase = Some(phase);
            self.recording_path = recording.path.clone();
            self.reconcile_recording(
                recording.path.as_deref(),
                phase,
                recording.finalized,
                recording.error.as_deref(),
            );
        }

        if self.pending_preview == Some(diagnostics.preview.paused) {
            self.pending_preview = None;
            self.message = Some(if diagnostics.preview.paused {
                "Preview pause confirmed by worker diagnostics.".into()
            } else {
                "Preview resume confirmed by worker diagnostics.".into()
            });
        }
        self.preview_paused = Some(diagnostics.preview.paused);

        if let Some(phase) = diagnostics.visualization.phase {
            self.rerun_phase = Some(phase);
            match phase {
                capture_protocol::wire::VisualizationPhase::Connecting
                    if self.pending_rerun == Some(true) =>
                {
                    self.pending_rerun = None;
                    self.message = Some(
                        "Rerun stream accepted; viewer connection remains unconfirmed.".into(),
                    );
                }
                capture_protocol::wire::VisualizationPhase::Connected
                    if self.pending_rerun == Some(true) =>
                {
                    self.pending_rerun = None;
                    self.message =
                        Some("Rerun connection confirmed by visualization diagnostics.".into());
                }
                capture_protocol::wire::VisualizationPhase::Disabled
                    if self.pending_rerun == Some(false) =>
                {
                    self.pending_rerun = None;
                    self.message = Some("Rerun stream disabled by worker diagnostics.".into());
                }
                capture_protocol::wire::VisualizationPhase::Failed => {
                    self.pending_rerun = None;
                    if let Some(error) = diagnostics.visualization.error.as_deref() {
                        self.latch_critical(&format!("Rerun backend failure: {error}"));
                    }
                    self.message = Some(
                        diagnostics
                            .visualization
                            .error
                            .clone()
                            .map(|error| format!("Rerun failed: {error}"))
                            .unwrap_or_else(|| {
                                "Rerun failed; worker diagnostics did not provide details.".into()
                            }),
                    );
                }
                _ => {}
            }
        }
        if let Some(error) = recording.error.as_deref() {
            self.latch_critical(&format!("Recording backend failure: {error}"));
        }
        self.resolve_pending_on_terminal(snapshot);
    }

    fn reconcile_delivery_failure(&mut self, message: &str) {
        let Some(label) = message.strip_suffix(" command failed") else {
            return;
        };
        let (recognized, pending) = match label {
            "Pause preview" | "Resume preview" => (true, self.pending_preview.take().is_some()),
            "Start recording" | "Stop recording" => (true, self.pending_recording.take().is_some()),
            "Open in Rerun" | "Disconnect Rerun" => (true, self.pending_rerun.take().is_some()),
            _ => (false, false),
        };
        if recognized {
            self.latch_critical(message);
            if pending {
                self.message = Some(format!(
                    "{label} delivery failed; applied state is unknown."
                ));
            }
        }
    }

    fn reconcile_recording(
        &mut self,
        diagnostic_path: Option<&str>,
        phase: capture_protocol::wire::RecordingPhase,
        finalized: bool,
        error: Option<&str>,
    ) {
        let pending = self.pending_recording.clone();
        match pending {
            Some(PendingRecording::Start { path }) if diagnostic_path == Some(path.as_str()) => {
                match phase {
                    capture_protocol::wire::RecordingPhase::Recording => {
                        self.pending_recording = None;
                        self.message = Some(format!("Recording active at {path}."));
                    }
                    capture_protocol::wire::RecordingPhase::Failed => {
                        self.pending_recording = None;
                        self.message = Some(format!(
                            "Recording start failed at {path}: {}",
                            error.unwrap_or("backend reported failure without details")
                        ));
                    }
                    _ => {}
                }
            }
            Some(PendingRecording::Stop { path }) if diagnostic_path == Some(path.as_str()) => {
                if finalized
                    && matches!(
                        phase,
                        capture_protocol::wire::RecordingPhase::Idle
                            | capture_protocol::wire::RecordingPhase::Completed
                    )
                {
                    self.pending_recording = None;
                    self.message = Some(format!("Recording finalized: {path}"));
                } else if phase == capture_protocol::wire::RecordingPhase::Failed {
                    self.pending_recording = None;
                    self.message = Some(format!(
                        "Recording finalization failed at {path}: {}",
                        error.unwrap_or("backend reported failure without details")
                    ));
                }
            }
            _ => {}
        }
    }

    fn resolve_pending_on_terminal(&mut self, snapshot: &Snapshot) {
        if !matches!(snapshot.phase, Phase::Completed | Phase::Error) {
            return;
        }
        let preview_pending = self.pending_preview.take().is_some();
        let recording_pending = self.pending_recording.take().is_some();
        let rerun_pending = self.pending_rerun.take().is_some();
        if preview_pending || recording_pending || rerun_pending {
            self.message = Some(format!(
                "Worker session ended before command state was confirmed: {}",
                snapshot.message
            ));
            self.latch_critical(&snapshot.message);
        }
    }

    fn latch_critical(&mut self, message: &str) {
        let message = message.trim();
        if message.is_empty() {
            return;
        }
        match self.critical_error.as_mut() {
            Some(current) if !current.contains(message) => {
                current.push_str(" · ");
                current.push_str(message);
            }
            Some(_) => {}
            None => self.critical_error = Some(message.to_owned()),
        }
    }

    fn reset(&mut self, source: Option<Source>, generation: Option<u64>) {
        *self = Self {
            source,
            generation,
            ..Self::default()
        };
    }
}

#[cfg(test)]
mod tests {
    use super::CommandState;
    use crate::{
        capture_protocol,
        capture_protocol::Source,
        process_supervisor::{Phase, Snapshot},
    };

    fn rerun_snapshot(
        generation: u64,
        phase: capture_protocol::wire::VisualizationPhase,
    ) -> Snapshot {
        let mut value = snapshot(
            generation,
            capture_protocol::wire::RecordingPhase::Idle,
            false,
        );
        value.diagnostics.as_mut().unwrap().visualization.phase = Some(phase);
        value
    }

    #[test]
    fn rerun_unconfirmed_connection_can_be_cancelled_without_claiming_connected() {
        use capture_protocol::{UiCommand, wire::VisualizationPhase};
        let mut state = CommandState::default();
        assert_eq!(state.rerun_command_target(), None);
        state.reconcile(&rerun_snapshot(61, VisualizationPhase::Disabled));
        assert_eq!(
            state.rerun_command_target(),
            Some((UiCommand::EnableRerun, true))
        );
        state.request_rerun(true);
        assert!(!state.rerun_action_available());
        state.reconcile(&rerun_snapshot(61, VisualizationPhase::Connecting));
        assert!(!state.rerun_pending());
        assert_eq!(state.rerun_phase(), Some(VisualizationPhase::Connecting));
        assert_eq!(
            state.rerun_command_target(),
            Some((UiCommand::DisableRerun, false))
        );
        state.request_rerun(false);
        state.reconcile(&rerun_snapshot(61, VisualizationPhase::Disabled));
        assert!(!state.rerun_pending());
        assert_eq!(
            state.rerun_command_target(),
            Some((UiCommand::EnableRerun, true))
        );
        assert_eq!(state.preview_paused(), Some(false));
        assert_eq!(
            state.recording_phase(),
            Some(capture_protocol::wire::RecordingPhase::Idle)
        );
    }

    #[test]
    fn rerun_failure_can_retry_and_stale_diagnostics_cannot_acknowledge_it() {
        use capture_protocol::{UiCommand, wire::VisualizationPhase};
        let mut state = CommandState::default();
        let mut failed = rerun_snapshot(62, VisualizationPhase::Failed);
        failed.diagnostics.as_mut().unwrap().visualization.error =
            Some("viewer unavailable".into());
        state.reconcile(&failed);
        assert!(state.has_error());
        assert_eq!(
            state.rerun_command_target(),
            Some((UiCommand::EnableRerun, true))
        );
        state.request_rerun(true);
        state.reconcile(&rerun_snapshot(61, VisualizationPhase::Connecting));
        assert!(state.rerun_pending());
        assert!(!state.rerun_action_available());
        state.reconcile(&rerun_snapshot(62, VisualizationPhase::Connecting));
        assert_eq!(state.rerun_phase(), Some(VisualizationPhase::Connecting));
        assert_eq!(
            state.rerun_command_target(),
            Some((UiCommand::DisableRerun, false))
        );
        assert!(state.has_error());
    }

    #[test]
    fn command_enqueue_stays_pending_and_rejection_preserves_applied_preview() {
        let mut state = CommandState::default();
        let snapshot = snapshot(41, capture_protocol::wire::RecordingPhase::Idle, false);
        state.reconcile(&snapshot);
        assert_eq!(state.preview_paused(), Some(false));
        state.request_preview(true);
        assert!(state.preview_pending());
        assert_eq!(state.preview_paused(), Some(false));
        state.reject_preview("capture command queue is full");
        assert!(!state.preview_pending());
        assert_eq!(state.preview_paused(), Some(false));
        assert!(state.message().unwrap().contains("rejected"));
    }

    #[test]
    fn stale_source_generation_diagnostics_do_not_replace_current_state() {
        let mut state = CommandState::default();
        state.reconcile(&snapshot(
            90,
            capture_protocol::wire::RecordingPhase::Recording,
            true,
        ));
        state.reconcile(&snapshot(
            89,
            capture_protocol::wire::RecordingPhase::Idle,
            false,
        ));
        assert_eq!(state.source_generation(), Some(90));
        assert_eq!(
            state.recording_phase(),
            Some(capture_protocol::wire::RecordingPhase::Recording)
        );
        assert_eq!(state.preview_paused(), Some(true));
        let mut stale_new_source =
            snapshot(89, capture_protocol::wire::RecordingPhase::Idle, false);
        stale_new_source.source = Some(Source::Camera);
        state.reconcile(&stale_new_source);
        assert_eq!(state.source_generation(), Some(90));
        assert_eq!(state.preview_paused(), Some(true));
        assert_eq!(
            state.recording_phase(),
            Some(capture_protocol::wire::RecordingPhase::Recording)
        );
    }

    #[test]
    fn explicit_launch_accepts_fresh_generations_without_a_starting_snapshot() {
        let mut state = CommandState::default();
        state.reconcile(&snapshot(
            90,
            capture_protocol::wire::RecordingPhase::Recording,
            true,
        ));
        state.request_preview(false);
        state.begin_source(Source::Synthetic);
        state.reconcile(&snapshot(
            1,
            capture_protocol::wire::RecordingPhase::Idle,
            false,
        ));
        assert_eq!(state.source_generation(), Some(1));
        assert_eq!(state.preview_paused(), Some(false));
        assert!(!state.preview_pending());
        assert_eq!(
            state.recording_phase(),
            Some(capture_protocol::wire::RecordingPhase::Idle)
        );
        state.reconcile(&snapshot(
            0,
            capture_protocol::wire::RecordingPhase::Recording,
            true,
        ));
        assert_eq!(state.source_generation(), Some(1));
        assert_eq!(state.preview_paused(), Some(false));
    }

    #[test]
    fn recording_is_not_finalized_until_current_path_reports_finalized() {
        let mut state = CommandState::default();
        state.reconcile(&snapshot(
            44,
            capture_protocol::wire::RecordingPhase::Recording,
            false,
        ));
        state.request_recording_stop("/scratch/current.mcap".into());
        let mut unrelated = snapshot(44, capture_protocol::wire::RecordingPhase::Completed, true);
        unrelated.diagnostics.as_mut().unwrap().recording.path = Some("/scratch/old.mcap".into());
        state.reconcile(&unrelated);
        assert!(state.recording_pending());
        assert!(!state.message().unwrap().contains("finalized:"));
        let mut current = snapshot(44, capture_protocol::wire::RecordingPhase::Completed, true);
        current.diagnostics.as_mut().unwrap().recording.path = Some("/scratch/current.mcap".into());
        state.reconcile(&current);
        assert!(!state.recording_pending());
        assert_eq!(
            state.message(),
            Some("Recording finalized: /scratch/current.mcap")
        );
    }

    #[test]
    fn recorded_failure_is_terminal_and_critical_error_survives_later_status_updates() {
        let mut state = CommandState::default();
        state.reconcile(&snapshot(
            52,
            capture_protocol::wire::RecordingPhase::Idle,
            false,
        ));
        state.request_recording_start("/scratch/active.mcap".into());
        let mut failed = snapshot(52, capture_protocol::wire::RecordingPhase::Failed, false);
        failed.diagnostics.as_mut().unwrap().recording.error = Some("disk write failed".into());
        state.reconcile(&failed);
        assert!(!state.recording_pending());
        assert!(state.message().unwrap().contains("disk write failed"));
        assert!(state.has_error());
        state.reconcile(&snapshot(
            52,
            capture_protocol::wire::RecordingPhase::Idle,
            false,
        ));
        assert!(state.message().unwrap().contains("disk write failed"));
    }

    #[gpui::test]
    async fn real_worker_pipe_acknowledges_preview_and_recording_without_stopping_preview(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{
            backend_paths,
            capture_protocol::UiCommand,
            process_supervisor::{Launch, Supervisor},
        };
        use std::{
            path::PathBuf,
            time::{Duration, Instant, SystemTime, UNIX_EPOCH},
        };

        cx.executor().allow_parking();
        let deadline = Instant::now() + Duration::from_secs(30);
        let supervisor = Supervisor::new();
        let executor = cx.background_executor.clone();
        let subscription = supervisor.subscribe();
        supervisor
            .start_source(
                Launch {
                    program: backend_paths::python(),
                    args: vec![
                        "-I".into(),
                        "-B".into(),
                        backend_paths::resource("capture_worker.py")
                            .display()
                            .to_string(),
                        "synthetic".into(),
                        "--accumulation-ms".into(),
                        "50".into(),
                        "--preview-fps".into(),
                        "30".into(),
                    ],
                    output: PathBuf::new(),
                    telemetry: true,
                },
                Some(Source::Synthetic),
            )
            .unwrap();
        let mut command_state = CommandState::default();
        let mut snapshot = wait_for_snapshot(
            &supervisor,
            &subscription,
            &executor,
            deadline,
            "worker session ready",
            |snapshot| {
                snapshot.phase == Phase::Running
                    && snapshot.frame.is_some()
                    && snapshot.diagnostics.as_ref().is_some_and(|diagnostics| {
                        diagnostics.recording.phase
                            == Some(capture_protocol::wire::RecordingPhase::Idle)
                            && diagnostics.visualization.phase.is_some()
                    })
            },
        )
        .await;
        command_state.reconcile(&snapshot);
        assert_eq!(command_state.preview_paused(), Some(false));

        supervisor
            .command(UiCommand::PausePreview, String::new(), 0)
            .unwrap();
        command_state.request_preview(true);
        snapshot = wait_for_snapshot(
            &supervisor,
            &subscription,
            &executor,
            deadline,
            "preview pause diagnostics",
            |snapshot| {
                snapshot
                    .diagnostics
                    .as_ref()
                    .is_some_and(|diagnostics| diagnostics.preview.paused)
            },
        )
        .await;
        command_state.reconcile(&snapshot);
        assert!(!command_state.preview_pending());
        assert_eq!(command_state.preview_paused(), Some(true));

        supervisor
            .command(UiCommand::ResumePreview, String::new(), 0)
            .unwrap();
        command_state.request_preview(false);
        snapshot = wait_for_snapshot(
            &supervisor,
            &subscription,
            &executor,
            deadline,
            "preview resume diagnostics",
            |snapshot| {
                snapshot.diagnostics.as_ref().is_some_and(|diagnostics| {
                    !diagnostics.preview.paused && diagnostics.preview.sequence.is_some()
                })
            },
        )
        .await;
        command_state.reconcile(&snapshot);
        assert_eq!(command_state.preview_paused(), Some(false));

        let scratch = std::env::var_os("TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let output = scratch.join(format!(
            "capture-command-state-{}-{nonce}.mcap",
            std::process::id()
        ));
        let output_text = output.display().to_string();
        supervisor
            .command(UiCommand::StartRecording, output_text.clone(), 50)
            .unwrap();
        command_state.request_recording_start(output_text.clone());
        snapshot = wait_for_snapshot(
            &supervisor,
            &subscription,
            &executor,
            deadline,
            "recording start diagnostics",
            |snapshot| {
                snapshot.diagnostics.as_ref().is_some_and(|diagnostics| {
                    diagnostics.recording.phase
                        == Some(capture_protocol::wire::RecordingPhase::Recording)
                        && diagnostics.recording.path.as_deref() == Some(output_text.as_str())
                })
            },
        )
        .await;
        command_state.reconcile(&snapshot);
        assert!(!command_state.recording_pending());
        assert_eq!(command_state.recording_active(), Some(true));
        let frame_before_stop = snapshot.frame.as_ref().unwrap().sequence;

        supervisor
            .command(UiCommand::StopRecording, String::new(), 0)
            .unwrap();
        command_state.request_recording_stop(output_text.clone());
        snapshot = wait_for_snapshot(
            &supervisor,
            &subscription,
            &executor,
            deadline,
            "recording finalization diagnostics",
            |snapshot| {
                snapshot.diagnostics.as_ref().is_some_and(|diagnostics| {
                    diagnostics.recording.finalized
                        && diagnostics.recording.path.as_deref() == Some(output_text.as_str())
                        && matches!(
                            diagnostics.recording.phase,
                            Some(capture_protocol::wire::RecordingPhase::Idle)
                                | Some(capture_protocol::wire::RecordingPhase::Completed)
                        )
                })
            },
        )
        .await;
        command_state.reconcile(&snapshot);
        assert!(!command_state.recording_pending());
        assert!(
            command_state
                .message()
                .unwrap()
                .contains(&format!("Recording finalized: {output_text}")),
            "unexpected command state message: {:?}",
            command_state.message()
        );
        assert_eq!(command_state.preview_paused(), Some(false));
        supervisor
            .command(UiCommand::ResumePreview, String::new(), 0)
            .unwrap();
        command_state.request_preview(false);
        let final_frame = snapshot
            .frame
            .as_ref()
            .map(|frame| frame.sequence)
            .unwrap_or(frame_before_stop);
        let continued = wait_for_snapshot(
            &supervisor,
            &subscription,
            &executor,
            deadline,
            "preview continuation after recording stop",
            |snapshot| {
                snapshot.phase == Phase::Running
                    && snapshot
                        .frame
                        .as_ref()
                        .is_some_and(|frame| frame.sequence > final_frame)
                    && snapshot
                        .diagnostics
                        .as_ref()
                        .is_some_and(|diagnostics| !diagnostics.preview.paused)
            },
        )
        .await;
        assert!(continued.frame.as_ref().unwrap().sequence > frame_before_stop);
        command_state.reconcile(&continued);
        assert!(!command_state.preview_pending());
        assert_eq!(command_state.preview_paused(), Some(false));

        let blocker = scratch.join(format!(
            "capture-command-state-blocker-{}-{nonce}",
            std::process::id()
        ));
        std::fs::write(&blocker, b"not a directory").unwrap();
        let failed_output = blocker.join("failed.mcap").display().to_string();
        supervisor
            .command(UiCommand::StartRecording, failed_output.clone(), 50)
            .unwrap();
        command_state.request_recording_start(failed_output.clone());
        snapshot = wait_for_snapshot(
            &supervisor,
            &subscription,
            &executor,
            deadline,
            "recording backend failure diagnostics",
            |snapshot| {
                snapshot.diagnostics.as_ref().is_some_and(|diagnostics| {
                    diagnostics.recording.phase
                        == Some(capture_protocol::wire::RecordingPhase::Failed)
                        && diagnostics.recording.path.as_deref() == Some(failed_output.as_str())
                        && diagnostics.recording.error.is_some()
                })
            },
        )
        .await;
        command_state.reconcile(&snapshot);
        assert!(!command_state.recording_pending());
        assert!(command_state.has_error());
        assert!(command_state.message().unwrap().contains("backend failure"));
        assert_eq!(snapshot.phase, Phase::Running);
        assert_eq!(command_state.preview_paused(), Some(false));
        let frame_before_failure = snapshot.frame.as_ref().unwrap().sequence;
        supervisor
            .command(UiCommand::ResumePreview, String::new(), 0)
            .unwrap();
        command_state.request_preview(false);
        let failure_continuity = wait_for_snapshot(
            &supervisor,
            &subscription,
            &executor,
            deadline,
            "worker session ready",
            |snapshot| {
                snapshot.phase == Phase::Running
                    && snapshot
                        .frame
                        .as_ref()
                        .is_some_and(|frame| frame.sequence > frame_before_failure)
                    && snapshot
                        .diagnostics
                        .as_ref()
                        .is_some_and(|diagnostics| !diagnostics.preview.paused)
            },
        )
        .await;
        assert!(failure_continuity.frame.as_ref().unwrap().sequence > frame_before_failure);
        command_state.reconcile(&failure_continuity);
        assert!(!command_state.preview_pending());
        std::fs::remove_file(blocker).unwrap();

        let inactive_supervisor = Supervisor::new();
        let error = inactive_supervisor
            .command(UiCommand::PausePreview, String::new(), 0)
            .unwrap_err();
        command_state.reject_preview(&error);
        assert_eq!(command_state.preview_paused(), Some(false));
        assert!(!command_state.preview_pending());
        supervisor.stop();
        let _ = wait_for_snapshot(
            &supervisor,
            &subscription,
            &executor,
            deadline,
            "worker shutdown completion",
            |snapshot| matches!(snapshot.phase, Phase::Completed | Phase::Error),
        )
        .await;
    }

    async fn wait_for_snapshot(
        supervisor: &crate::process_supervisor::Supervisor,
        subscription: &crate::process_supervisor::SnapshotSubscription,
        executor: &gpui::BackgroundExecutor,
        deadline: std::time::Instant,
        stage: &'static str,
        predicate: impl Fn(&Snapshot) -> bool,
    ) -> Snapshot {
        use std::{
            future::{Future, poll_fn},
            task::Poll,
        };

        loop {
            let snapshot = supervisor.snapshot();
            if predicate(&snapshot) {
                return snapshot;
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let mut changed = Box::pin(subscription.changed());
            let mut timeout = Box::pin(executor.timer(remaining));
            let changed = poll_fn(|context| {
                if let Poll::Ready(changed) = changed.as_mut().poll(context) {
                    Poll::Ready(changed)
                } else if timeout.as_mut().poll(context).is_ready() {
                    Poll::Ready(false)
                } else {
                    Poll::Pending
                }
            })
            .await;
            let evidence = supervisor.snapshot();
            assert!(
                changed,
                "worker watchdog expired at {stage}: phase={:?}, message={}, source={:?}, stderr={}, frame_sequence={:?}, configuration_generation={:?}, diagnostics={:?}",
                evidence.phase,
                evidence.message,
                evidence.source,
                evidence.stderr,
                evidence.frame.as_ref().map(|frame| frame.sequence),
                evidence
                    .configuration_state
                    .as_ref()
                    .map(|state| state.session_generation),
                evidence.diagnostics
            );
        }
    }

    fn snapshot(
        generation: u64,
        recording_phase: capture_protocol::wire::RecordingPhase,
        preview_paused: bool,
    ) -> Snapshot {
        use capture_protocol::{
            AcquisitionDiagnostics, Diagnostics, PreviewDiagnostics, RecordingDiagnostics,
            VisualizationDiagnostics,
        };
        let mut snapshot = Snapshot {
            phase: Phase::Running,
            source: Some(Source::Synthetic),
            ..Snapshot::default()
        };
        let configuration = crate::capture_protocol::configuration::ConfigurationState {
            session_generation: generation,
            request_id: 1,
            requested: Default::default(),
            current: None,
            current_origin: capture_protocol::wire::ValueOrigin::Unknown,
            applied: None,
            applied_origin: capture_protocol::wire::ValueOrigin::Unknown,
            apply_status: capture_protocol::wire::ApplyStatus::NotRequested,
            readback_mode: capture_protocol::wire::ReadbackMode::Unavailable,
            acknowledged_request_id: 0,
            transport: Default::default(),
            visualization: Default::default(),
            recording: crate::capture_protocol::configuration::RecordingState {
                session_generation: generation,
                ..Default::default()
            },
            error: None,
        };
        snapshot.configuration_state = Some(configuration);
        snapshot.diagnostics = Some(Diagnostics {
            acquisition: AcquisitionDiagnostics {
                sensor_clock_us: None,
                total_events: None,
                positive_events: None,
                negative_events: None,
                total_rate_hz: None,
                positive_rate_hz: None,
                negative_rate_hz: None,
                backlog: None,
                dropped_packets: None,
                dropped_packets_available: false,
                delivery_latency_ms: None,
                driver_status_available: false,
            },
            recording: RecordingDiagnostics {
                phase: Some(recording_phase),
                path: Some("/scratch/active.mcap".into()),
                bytes_written: Some(0),
                events_written: Some(0),
                triggers_written: Some(0),
                queue_bytes: Some(0),
                finalized: recording_phase == capture_protocol::wire::RecordingPhase::Completed,
                error: None,
            },
            preview: PreviewDiagnostics {
                sequence: Some(1),
                fps: Some(30.0),
                accumulation_ms: Some(50),
                paused: preview_paused,
                skipped_batches: Some(0),
                processing_ms: Some(0.0),
            },
            visualization: VisualizationDiagnostics {
                phase: Some(capture_protocol::wire::VisualizationPhase::Disabled),
                sampled_events: Some(0),
                skipped_batches: Some(0),
                queue_bytes: Some(0),
                error: None,
            },
        });
        snapshot
    }
}
