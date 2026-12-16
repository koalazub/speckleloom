use crate::capture_protocol::Source;
use crate::process_supervisor::Phase;

pub const OPEN_RECORDING_LABEL: &str = "Open Recording…";
pub const REPLAY_FROM_START_LABEL: &str = "↺ Replay from Start";
pub const LOOP_REPLAY_LABEL: &str = "↻ Loop";
pub const STOP_REPLAY_LABEL: &str = "Stop Replay";
pub const STOPPING_REPLAY_LABEL: &str = "Stopping Replay…";
pub const OPEN_RECORDING_STOPPING_REASON: &str = "Wait for the replay to stop.";
pub const OPEN_RECORDING_RECORDING_REASON: &str =
    "Stop Recording before opening another recording.";
pub const LOOP_REPLAY_FAILED_REASON: &str = "Loop is unavailable after a replay failure.";
pub const SESSION_CLOSING_REASON: &str = "The session is closing.";
pub const STOPPING_PREVIEW_REASON: &str = "Wait for the preview to stop.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionAvailability {
    Hidden,
    Enabled,
    Disabled(&'static str),
}

impl ActionAvailability {
    pub fn is_visible(self) -> bool {
        !matches!(self, Self::Hidden)
    }

    pub fn is_enabled(self) -> bool {
        matches!(self, Self::Enabled)
    }

    pub fn blocked_reason(self) -> Option<&'static str> {
        match self {
            Self::Disabled(reason) => Some(reason),
            Self::Hidden | Self::Enabled => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayStage {
    Idle,
    Loading,
    Running,
    Stopping,
    Failed,
    Completed,
}

impl ReplayStage {
    pub fn from_phase(phase: &Phase) -> Self {
        match phase {
            Phase::Idle => Self::Idle,
            Phase::Starting => Self::Loading,
            Phase::Running => Self::Running,
            Phase::Stopping => Self::Stopping,
            Phase::Error => Self::Failed,
            Phase::Completed => Self::Completed,
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Loading | Self::Running | Self::Stopping)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrimaryAction {
    StartCamera,
    StartSynthetic,
    StopPreview,
    StoppingPreview,
    OpenRecording,
    ReplayRecording,
    StopReplay,
    StoppingReplay,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellContext {
    Live {
        source: Source,
        phase: Phase,
        has_image: bool,
        closing: bool,
        recording_active: bool,
    },
    Replay {
        stage: ReplayStage,
        loaded: bool,
        looping: bool,
        closing: bool,
        has_image: bool,
    },
}

impl ShellContext {
    pub fn live(
        source: Source,
        phase: &Phase,
        has_image: bool,
        closing: bool,
        recording_active: bool,
    ) -> Self {
        Self::Live {
            source,
            phase: phase.clone(),
            has_image,
            closing,
            recording_active,
        }
    }

    pub fn replay(
        stage: ReplayStage,
        loaded: bool,
        looping: bool,
        closing: bool,
        has_image: bool,
    ) -> Self {
        Self::Replay {
            stage,
            loaded,
            looping,
            closing,
            has_image,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShellActions {
    pub primary_action: PrimaryAction,
    pub primary_label: &'static str,
    pub primary: ActionAvailability,
    pub replay_stage: Option<ReplayStage>,
    pub open_recording: ActionAvailability,
    pub replay_restart: ActionAvailability,
    pub replay_loop: ActionAvailability,
    pub replay_loop_checked: bool,
    pub focus: ActionAvailability,
}

impl ShellActions {
    #[cfg(any(test, feature = "test-support"))]
    pub fn new(
        selected_source: Source,
        phase: &Phase,
        has_image: bool,
        closing: bool,
        replay_loaded: bool,
        replay_looping: bool,
    ) -> Self {
        let context = if selected_source == Source::Replay {
            ShellContext::replay(
                ReplayStage::from_phase(phase),
                replay_loaded,
                replay_looping,
                closing,
                has_image,
            )
        } else {
            ShellContext::live(selected_source, phase, has_image, closing, false)
        };
        Self::from_context(&context)
    }

    pub fn new_with_recording(
        selected_source: Source,
        phase: &Phase,
        has_image: bool,
        closing: bool,
        replay_loaded: bool,
        replay_looping: bool,
        recording_active: bool,
    ) -> Self {
        let context = if selected_source == Source::Replay {
            ShellContext::replay(
                ReplayStage::from_phase(phase),
                replay_loaded,
                replay_looping,
                closing,
                has_image,
            )
        } else {
            ShellContext::live(selected_source, phase, has_image, closing, recording_active)
        };
        Self::from_context(&context)
    }

    pub fn from_context(context: &ShellContext) -> Self {
        match context {
            ShellContext::Replay {
                stage,
                loaded,
                looping,
                closing,
                has_image,
            } => Self::replay_actions(*stage, *loaded, *looping, *closing, *has_image),
            ShellContext::Live {
                source,
                phase,
                has_image,
                closing,
                recording_active,
            } => Self::live_actions(source, phase, *has_image, *closing, *recording_active),
        }
    }

    fn replay_actions(
        stage: ReplayStage,
        loaded: bool,
        looping: bool,
        closing: bool,
        has_image: bool,
    ) -> Self {
        let focus = if has_image && !closing {
            ActionAvailability::Enabled
        } else {
            ActionAvailability::Hidden
        };
        let (primary_action, primary_label) = match stage {
            ReplayStage::Loading | ReplayStage::Running => {
                (PrimaryAction::StopReplay, STOP_REPLAY_LABEL)
            }
            ReplayStage::Stopping => (PrimaryAction::StoppingReplay, STOPPING_REPLAY_LABEL),
            ReplayStage::Idle | ReplayStage::Completed if loaded => {
                (PrimaryAction::ReplayRecording, REPLAY_FROM_START_LABEL)
            }
            ReplayStage::Idle | ReplayStage::Completed | ReplayStage::Failed => {
                (PrimaryAction::OpenRecording, OPEN_RECORDING_LABEL)
            }
        };
        let open_recording = if !closing
            && (stage.is_active() || primary_action == PrimaryAction::ReplayRecording)
        {
            ActionAvailability::Enabled
        } else {
            ActionAvailability::Hidden
        };
        let replay_restart = if !closing
            && loaded
            && !stage.is_active()
            && primary_action != PrimaryAction::ReplayRecording
        {
            ActionAvailability::Enabled
        } else {
            ActionAvailability::Hidden
        };
        let replay_loop = if !loaded {
            ActionAvailability::Hidden
        } else if closing {
            ActionAvailability::Disabled(SESSION_CLOSING_REASON)
        } else if stage == ReplayStage::Failed {
            ActionAvailability::Disabled(LOOP_REPLAY_FAILED_REASON)
        } else if stage == ReplayStage::Stopping {
            ActionAvailability::Disabled(OPEN_RECORDING_STOPPING_REASON)
        } else {
            ActionAvailability::Enabled
        };
        let primary = if closing {
            ActionAvailability::Disabled(SESSION_CLOSING_REASON)
        } else if primary_action == PrimaryAction::StoppingReplay {
            ActionAvailability::Disabled(OPEN_RECORDING_STOPPING_REASON)
        } else {
            ActionAvailability::Enabled
        };
        Self {
            primary_action,
            primary_label,
            primary,
            replay_stage: Some(stage),
            open_recording,
            replay_restart,
            replay_loop,
            replay_loop_checked: loaded && looping,
            focus,
        }
    }

    fn live_actions(
        selected_source: &Source,
        phase: &Phase,
        has_image: bool,
        closing: bool,
        recording_active: bool,
    ) -> Self {
        let focus = if has_image && !closing {
            ActionAvailability::Enabled
        } else {
            ActionAvailability::Hidden
        };
        let (primary_action, primary_label) = match phase {
            Phase::Starting | Phase::Running => (PrimaryAction::StopPreview, "Stop Preview"),
            Phase::Stopping => (PrimaryAction::StoppingPreview, "Stopping Preview…"),
            _ if *selected_source == Source::Camera => {
                (PrimaryAction::StartCamera, "Start Camera Preview")
            }
            _ => (PrimaryAction::StartSynthetic, "Start Synthetic Preview"),
        };
        let open_recording = if closing {
            ActionAvailability::Hidden
        } else if recording_active {
            ActionAvailability::Disabled(OPEN_RECORDING_RECORDING_REASON)
        } else {
            ActionAvailability::Enabled
        };
        let primary = if closing {
            ActionAvailability::Disabled(SESSION_CLOSING_REASON)
        } else if primary_action == PrimaryAction::StoppingPreview {
            ActionAvailability::Disabled(STOPPING_PREVIEW_REASON)
        } else {
            ActionAvailability::Enabled
        };
        Self {
            primary_action,
            primary_label,
            primary,
            replay_stage: None,
            open_recording,
            replay_restart: ActionAvailability::Hidden,
            replay_loop: ActionAvailability::Hidden,
            replay_loop_checked: false,
            focus,
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn primary_action_label(source: Source, active: bool, stopping: bool) -> &'static str {
    let phase = if stopping {
        Phase::Stopping
    } else if active {
        Phase::Running
    } else {
        Phase::Idle
    };
    ShellActions::new(source, &phase, false, false, false, false).primary_label
}

pub fn source_description(source: Source) -> &'static str {
    match source {
        Source::Camera => "Preview a connected event camera without recording.",
        Source::Synthetic => "Preview generated test events without a camera.",
        Source::Replay => "Open an MCAP or raw EVT3 recording.",
    }
}

pub fn phase_label(source: Source, phase: &Phase) -> &'static str {
    match (source == Source::Replay, phase) {
        (_, Phase::Idle) => "Ready",
        (true, Phase::Starting) => "Loading replay",
        (true, Phase::Running) => "Replaying",
        (true, Phase::Stopping) => "Stopping replay",
        (true, Phase::Completed) => "Replay finished",
        (true, Phase::Error) => "Replay failed",
        (false, Phase::Starting) => "Starting preview",
        (false, Phase::Running) => "Previewing",
        (false, Phase::Stopping) => "Stopping preview",
        (false, Phase::Completed) => "Preview stopped",
        (false, Phase::Error) => "Preview failed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_action_tracks_source_and_capture_phase() {
        assert_eq!(
            primary_action_label(Source::Camera, false, false),
            "Start Camera Preview"
        );
        assert_eq!(
            primary_action_label(Source::Synthetic, false, false),
            "Start Synthetic Preview"
        );
        assert_eq!(
            primary_action_label(Source::Synthetic, true, false),
            "Stop Preview"
        );
        assert_eq!(
            primary_action_label(Source::Camera, false, true),
            "Stopping Preview…"
        );
        assert_eq!(
            primary_action_label(Source::Replay, true, false),
            "Stop Replay"
        );
        assert_eq!(
            primary_action_label(Source::Replay, false, true),
            "Stopping Replay…"
        );
        assert_eq!(
            primary_action_label(Source::Replay, false, false),
            OPEN_RECORDING_LABEL
        );
    }

    #[test]
    fn replay_without_a_recording_offers_open_from_idle_failed_and_completed() {
        for phase in [Phase::Idle, Phase::Error, Phase::Completed] {
            let actions = ShellActions::new(Source::Replay, &phase, false, false, false, false);
            assert_eq!(actions.primary_action, PrimaryAction::OpenRecording);
            assert_eq!(actions.primary_label, OPEN_RECORDING_LABEL);
            assert!(actions.primary.is_enabled());
            assert!(!actions.open_recording.is_visible());
            assert!(!actions.replay_restart.is_visible());
            assert!(!actions.replay_loop.is_visible());
            assert!(!actions.focus.is_visible());
        }
    }

    #[test]
    fn completed_replay_keeps_the_recording_and_offers_replay_from_start() {
        let actions =
            ShellActions::new(Source::Replay, &Phase::Completed, false, false, true, false);
        assert_eq!(actions.primary_action, PrimaryAction::ReplayRecording);
        assert_eq!(actions.primary_label, REPLAY_FROM_START_LABEL);
        assert!(actions.primary.is_enabled());
        assert!(actions.open_recording.is_visible());
        assert!(actions.open_recording.is_enabled());
        assert!(!actions.replay_restart.is_visible());
        assert!(actions.replay_loop.is_visible());
        assert!(actions.replay_loop.is_enabled());
        assert!(!actions.replay_loop_checked);
        assert!(!actions.focus.is_visible());
    }

    #[test]
    fn failed_replay_opens_another_recording_and_disables_loop() {
        let actions = ShellActions::new(Source::Replay, &Phase::Error, false, false, true, false);
        assert_eq!(actions.primary_action, PrimaryAction::OpenRecording);
        assert_eq!(actions.primary_label, OPEN_RECORDING_LABEL);
        assert!(actions.primary.is_enabled());
        assert!(!actions.open_recording.is_visible());
        assert!(actions.replay_restart.is_visible());
        assert!(actions.replay_restart.is_enabled());
        assert!(actions.replay_loop.is_visible());
        assert!(!actions.replay_loop.is_enabled());
        assert_eq!(
            actions.replay_loop.blocked_reason(),
            Some(LOOP_REPLAY_FAILED_REASON)
        );
    }

    #[test]
    fn replay_running_keeps_stop_primary_and_loops_until_the_worker_ends() {
        for phase in [Phase::Starting, Phase::Running] {
            let actions = ShellActions::new(Source::Replay, &phase, true, false, true, true);
            assert_eq!(actions.replay_stage, Some(ReplayStage::from_phase(&phase)));
            assert_eq!(actions.primary_action, PrimaryAction::StopReplay);
            assert_eq!(actions.primary_label, STOP_REPLAY_LABEL);
            assert!(actions.primary.is_enabled());
            assert!(actions.open_recording.is_visible());
            assert!(actions.open_recording.is_enabled());
            assert_eq!(actions.open_recording.blocked_reason(), None);
            assert!(!actions.replay_restart.is_visible());
            assert!(actions.replay_loop.is_visible());
            assert!(actions.replay_loop.is_enabled());
            assert!(actions.replay_loop_checked);
            assert!(actions.focus.is_visible());
        }
    }

    #[test]
    fn replay_stopping_disables_every_secondary_action_until_the_worker_exits() {
        let actions = ShellActions::new(Source::Replay, &Phase::Stopping, true, false, true, false);
        assert_eq!(actions.primary_action, PrimaryAction::StoppingReplay);
        assert_eq!(actions.primary_label, STOPPING_REPLAY_LABEL);
        assert!(!actions.primary.is_enabled());
        assert!(actions.open_recording.is_visible());
        assert!(actions.open_recording.is_enabled());
        assert_eq!(actions.open_recording.blocked_reason(), None);
        assert!(!actions.replay_restart.is_visible());
        assert!(actions.replay_loop.is_visible());
        assert!(!actions.replay_loop.is_enabled());
        assert_eq!(
            actions.replay_loop.blocked_reason(),
            Some(OPEN_RECORDING_STOPPING_REASON)
        );
    }

    #[test]
    fn closing_disables_the_primary_but_keeps_loop_visible_and_disabled() {
        let actions = ShellActions::new(Source::Replay, &Phase::Running, true, true, true, false);
        assert!(!actions.primary.is_enabled());
        assert_eq!(
            actions.primary.blocked_reason(),
            Some(SESSION_CLOSING_REASON)
        );
        assert!(!actions.open_recording.is_visible());
        assert!(!actions.replay_restart.is_visible());
        assert!(actions.replay_loop.is_visible());
        assert!(!actions.replay_loop.is_enabled());
        assert_eq!(
            actions.replay_loop.blocked_reason(),
            Some(SESSION_CLOSING_REASON)
        );
        assert!(!actions.focus.is_visible());
        let completed =
            ShellActions::new(Source::Replay, &Phase::Completed, false, true, true, true);
        assert_eq!(completed.primary_action, PrimaryAction::ReplayRecording);
        assert!(!completed.primary.is_enabled());
        assert!(!completed.open_recording.is_visible());
        assert!(completed.replay_loop.is_visible());
        assert!(!completed.replay_loop.is_enabled());
        let camera = ShellActions::new(Source::Camera, &Phase::Idle, false, true, false, false);
        assert!(!camera.primary.is_enabled());
        assert_eq!(camera.primary_label, "Start Camera Preview");
        assert!(!camera.open_recording.is_visible());
        assert!(!camera.focus.is_visible());
    }

    #[test]
    fn open_recording_is_available_from_every_source_without_an_active_session() {
        for source in [Source::Camera, Source::Synthetic] {
            for phase in [Phase::Idle, Phase::Completed, Phase::Error] {
                let actions = ShellActions::new(source, &phase, false, false, false, false);
                assert!(actions.open_recording.is_visible(), "{source:?} {phase:?}");
                assert!(actions.open_recording.is_enabled(), "{source:?} {phase:?}");
                assert_eq!(actions.replay_stage, None);
                assert!(!actions.replay_restart.is_visible());
                assert!(!actions.replay_loop.is_visible());
                assert!(!actions.focus.is_visible());
            }
            for phase in [Phase::Starting, Phase::Running, Phase::Stopping] {
                let actions = ShellActions::new(source, &phase, true, false, false, false);
                assert!(actions.open_recording.is_visible(), "{source:?} {phase:?}");
                assert!(actions.open_recording.is_enabled(), "{source:?} {phase:?}");
            }
            let recording = ShellActions::new_with_recording(
                source,
                &Phase::Running,
                true,
                false,
                false,
                false,
                true,
            );
            assert!(recording.open_recording.is_visible());
            assert!(!recording.open_recording.is_enabled());
            assert_eq!(
                recording.open_recording.blocked_reason(),
                Some(OPEN_RECORDING_RECORDING_REASON)
            );
        }
        for phase in [Phase::Idle, Phase::Completed, Phase::Error] {
            let actions = ShellActions::new(Source::Replay, &phase, false, false, false, false);
            assert_eq!(actions.primary_action, PrimaryAction::OpenRecording);
            assert!(actions.primary.is_enabled());
        }
    }

    #[test]
    fn typed_shell_contexts_match_the_legacy_boolean_constructors() {
        let contexts = [
            (
                ShellContext::live(Source::Camera, &Phase::Running, true, false, true),
                ShellActions::new_with_recording(
                    Source::Camera,
                    &Phase::Running,
                    true,
                    false,
                    false,
                    false,
                    true,
                ),
            ),
            (
                ShellContext::replay(ReplayStage::Running, true, true, false, false),
                ShellActions::new(Source::Replay, &Phase::Running, false, false, true, true),
            ),
            (
                ShellContext::replay(ReplayStage::Completed, true, false, true, true),
                ShellActions::new(Source::Replay, &Phase::Completed, true, true, true, false),
            ),
        ];
        for (context, legacy) in contexts {
            assert_eq!(ShellActions::from_context(&context), legacy);
        }
        let live = ShellContext::live(Source::Camera, &Phase::Idle, false, false, false);
        let actions = ShellActions::from_context(&live);
        assert_eq!(actions.replay_stage, None);
        assert!(!actions.focus.is_visible());
    }
}
