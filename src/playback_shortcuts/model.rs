use super::binding::ShortcutKey;
use app_service_core::PlaybackShortcuts as CorePlaybackShortcuts;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PlaybackAction {
    TogglePlayback,
    SeekBackward,
    SeekForward,
    SeekBackwardLong,
    SeekForwardLong,
    StepBackward,
    StepForward,
    JumpStart,
    JumpEnd,
    SpeedDown,
    SpeedUp,
    ToggleLoop,
    SetInPoint,
    SetOutPoint,
    ClearRange,
}

pub(crate) const PLAYBACK_ACTIONS: [PlaybackAction; 15] = [
    PlaybackAction::TogglePlayback,
    PlaybackAction::SeekBackward,
    PlaybackAction::SeekForward,
    PlaybackAction::SeekBackwardLong,
    PlaybackAction::SeekForwardLong,
    PlaybackAction::StepBackward,
    PlaybackAction::StepForward,
    PlaybackAction::JumpStart,
    PlaybackAction::JumpEnd,
    PlaybackAction::SpeedDown,
    PlaybackAction::SpeedUp,
    PlaybackAction::ToggleLoop,
    PlaybackAction::SetInPoint,
    PlaybackAction::SetOutPoint,
    PlaybackAction::ClearRange,
];

impl PlaybackAction {
    pub(crate) fn to_core(self) -> app_service_core::PlaybackAction {
        match self {
            Self::TogglePlayback => app_service_core::PlaybackAction::TogglePlayback,
            Self::SeekBackward => app_service_core::PlaybackAction::SeekBackward,
            Self::SeekForward => app_service_core::PlaybackAction::SeekForward,
            Self::SeekBackwardLong => app_service_core::PlaybackAction::SeekBackwardLong,
            Self::SeekForwardLong => app_service_core::PlaybackAction::SeekForwardLong,
            Self::StepBackward => app_service_core::PlaybackAction::StepBackward,
            Self::StepForward => app_service_core::PlaybackAction::StepForward,
            Self::JumpStart => app_service_core::PlaybackAction::JumpStart,
            Self::JumpEnd => app_service_core::PlaybackAction::JumpEnd,
            Self::SpeedDown => app_service_core::PlaybackAction::SpeedDown,
            Self::SpeedUp => app_service_core::PlaybackAction::SpeedUp,
            Self::ToggleLoop => app_service_core::PlaybackAction::ToggleLoop,
            Self::SetInPoint => app_service_core::PlaybackAction::SetInPoint,
            Self::SetOutPoint => app_service_core::PlaybackAction::SetOutPoint,
            Self::ClearRange => app_service_core::PlaybackAction::ClearRange,
        }
    }

    fn from_core(action: app_service_core::PlaybackAction) -> Self {
        match action {
            app_service_core::PlaybackAction::TogglePlayback => Self::TogglePlayback,
            app_service_core::PlaybackAction::SeekBackward => Self::SeekBackward,
            app_service_core::PlaybackAction::SeekForward => Self::SeekForward,
            app_service_core::PlaybackAction::SeekBackwardLong => Self::SeekBackwardLong,
            app_service_core::PlaybackAction::SeekForwardLong => Self::SeekForwardLong,
            app_service_core::PlaybackAction::StepBackward => Self::StepBackward,
            app_service_core::PlaybackAction::StepForward => Self::StepForward,
            app_service_core::PlaybackAction::JumpStart => Self::JumpStart,
            app_service_core::PlaybackAction::JumpEnd => Self::JumpEnd,
            app_service_core::PlaybackAction::SpeedDown => Self::SpeedDown,
            app_service_core::PlaybackAction::SpeedUp => Self::SpeedUp,
            app_service_core::PlaybackAction::ToggleLoop => Self::ToggleLoop,
            app_service_core::PlaybackAction::SetInPoint => Self::SetInPoint,
            app_service_core::PlaybackAction::SetOutPoint => Self::SetOutPoint,
            app_service_core::PlaybackAction::ClearRange => Self::ClearRange,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        self.to_core().label()
    }

    pub(crate) fn description(self) -> &'static str {
        match self {
            Self::TogglePlayback => "Starts or pauses replay at the current position.",
            Self::SeekBackward | Self::SeekBackwardLong => {
                "Moves the replay cursor backward inside the recording."
            }
            Self::SeekForward | Self::SeekForwardLong => {
                "Moves the replay cursor forward inside the recording."
            }
            Self::StepBackward => "Moves to the previous decoded event.",
            Self::StepForward => "Moves to the next decoded event.",
            Self::JumpStart => "Seeks to the first recorded sensor time.",
            Self::JumpEnd => "Seeks to the last recorded sensor time.",
            Self::SpeedDown | Self::SpeedUp => "Changes the replay rate.",
            Self::ToggleLoop => {
                "Repeats the In/Out selection, or the whole recording when no selection is set."
            }
            Self::SetInPoint => "Sets the loop start at the current replay cursor.",
            Self::SetOutPoint => "Sets the loop end at the current replay cursor.",
            Self::ClearRange => "Removes the loop In and Out points.",
        }
    }

    pub(crate) fn config_key(self) -> &'static str {
        self.to_core().config_key()
    }

    pub(crate) fn from_config_key(value: &str) -> Option<Self> {
        app_service_core::PlaybackAction::from_config_key(value).map(Self::from_core)
    }

    #[cfg(test)]
    pub(crate) fn index(self) -> usize {
        self.to_core().index()
    }
}

#[derive(Debug)]
pub(crate) struct PlaybackShortcutError {
    source: app_service_core::ShortcutError,
}

impl std::fmt::Display for PlaybackShortcutError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.source)
    }
}

impl std::error::Error for PlaybackShortcutError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PlaybackShortcuts {
    core: CorePlaybackShortcuts,
}

impl From<CorePlaybackShortcuts> for PlaybackShortcuts {
    fn from(core: CorePlaybackShortcuts) -> Self {
        Self { core }
    }
}

impl PlaybackShortcuts {
    pub(crate) fn to_core(&self) -> CorePlaybackShortcuts {
        self.core.clone()
    }

    pub(crate) fn bindings(&self, action: PlaybackAction) -> &[String] {
        self.core.bindings(action.to_core())
    }

    #[cfg(test)]
    pub(crate) fn set_bindings(
        &mut self,
        action: PlaybackAction,
        bindings: Vec<String>,
    ) -> Result<(), PlaybackShortcutError> {
        self.core
            .set_bindings(action.to_core(), bindings)
            .map_err(|source| PlaybackShortcutError { source })
    }

    pub(crate) fn set_bindings_for_load(
        &mut self,
        action: PlaybackAction,
        bindings: Vec<String>,
    ) -> Result<(), PlaybackShortcutError> {
        self.core
            .set_bindings_for_load(action.to_core(), bindings)
            .map_err(|source| PlaybackShortcutError { source })
    }

    pub(crate) fn replace(
        &mut self,
        action: PlaybackAction,
        binding: &str,
    ) -> Result<(), PlaybackShortcutError> {
        self.core
            .replace(action.to_core(), binding)
            .map_err(|source| PlaybackShortcutError { source })
    }

    #[cfg(test)]
    pub(crate) fn validate(&self) -> Result<(), PlaybackShortcutError> {
        self.core
            .validate()
            .map_err(|source| PlaybackShortcutError { source })
    }

    pub(crate) fn action_for_key(&self, typed: &ShortcutKey) -> Option<PlaybackAction> {
        self.core
            .action_for_key(typed)
            .map(PlaybackAction::from_core)
    }

    pub(crate) fn display_bindings(&self, action: PlaybackAction) -> String {
        self.core.display_bindings(action.to_core())
    }

    pub(crate) fn describe(&self) -> String {
        format!(
            "{} toggles playback. {} and {} seek 5 seconds. {} and {} seek 10 seconds. {} and {} step events. {} and {} jump to the ends. {} sets In. {} sets Out. {} clears the range. {} toggles loop playback. Shortcuts are configurable in Settings.",
            self.display_bindings(PlaybackAction::TogglePlayback),
            self.display_bindings(PlaybackAction::SeekBackward),
            self.display_bindings(PlaybackAction::SeekForward),
            self.display_bindings(PlaybackAction::SeekBackwardLong),
            self.display_bindings(PlaybackAction::SeekForwardLong),
            self.display_bindings(PlaybackAction::StepBackward),
            self.display_bindings(PlaybackAction::StepForward),
            self.display_bindings(PlaybackAction::JumpStart),
            self.display_bindings(PlaybackAction::JumpEnd),
            self.display_bindings(PlaybackAction::SetInPoint),
            self.display_bindings(PlaybackAction::SetOutPoint),
            self.display_bindings(PlaybackAction::ClearRange),
            self.display_bindings(PlaybackAction::ToggleLoop),
        )
    }

    pub(crate) fn config_pairs(&self) -> Vec<(String, String)> {
        PLAYBACK_ACTIONS
            .into_iter()
            .map(|action| {
                (
                    action.config_key().to_owned(),
                    self.core.bindings(action.to_core()).join(";"),
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{PLAYBACK_ACTIONS, PlaybackAction, PlaybackShortcuts};
    use crate::playback_shortcuts::{KeyModifiers, ShortcutKey};

    #[test]
    fn indexes_cover_all_actions_without_searching() {
        for (index, action) in PLAYBACK_ACTIONS.into_iter().enumerate() {
            assert_eq!(action.index(), index);
            assert_eq!(
                PlaybackAction::from_config_key(action.config_key()),
                Some(action)
            );
        }
    }

    #[test]
    fn matching_and_validation_run_independently() {
        let mut shortcuts = PlaybackShortcuts::default();
        let space = ShortcutKey::new("space", KeyModifiers::NONE);
        assert_eq!(
            shortcuts.action_for_key(&space),
            Some(PlaybackAction::TogglePlayback)
        );
        shortcuts
            .replace(PlaybackAction::TogglePlayback, "shift-space")
            .expect("replace toggle playback binding");
        assert_eq!(shortcuts.action_for_key(&space), None);
        let shift_space = ShortcutKey::new(
            "space",
            KeyModifiers {
                shift: true,
                ..KeyModifiers::NONE
            },
        );
        assert_eq!(
            shortcuts.action_for_key(&shift_space),
            Some(PlaybackAction::TogglePlayback)
        );
        assert!(
            shortcuts
                .replace(PlaybackAction::TogglePlayback, "left")
                .is_err()
        );
    }

    #[test]
    fn action_and_shortcut_policy_match_the_shared_service_core() {
        assert_eq!(
            PLAYBACK_ACTIONS.len(),
            app_service_core::PLAYBACK_ACTIONS.len()
        );
        for (action, core_action) in PLAYBACK_ACTIONS
            .into_iter()
            .zip(app_service_core::PLAYBACK_ACTIONS)
        {
            assert_eq!(action.to_core(), core_action);
            assert_eq!(action.label(), core_action.label());
            assert_eq!(action.config_key(), core_action.config_key());
            assert_eq!(action.index(), core_action.index());
            assert_eq!(
                PlaybackAction::from_config_key(core_action.config_key()),
                Some(action)
            );
            let core_shortcuts = app_service_core::PlaybackShortcuts::default();
            assert_eq!(
                shortcuts().display_bindings(action),
                core_shortcuts.display_bindings(core_action)
            );
            assert_eq!(
                shortcuts().bindings(action),
                core_shortcuts.bindings(core_action)
            );
        }
        let mut local = shortcuts();
        let mut core = app_service_core::PlaybackShortcuts::default();
        local
            .replace(PlaybackAction::TogglePlayback, "shift-space")
            .expect("replace local toggle playback binding");
        core.replace(
            app_service_core::PlaybackAction::TogglePlayback,
            "shift-space",
        )
        .expect("playback shortcut model test operation");
        assert_eq!(local.to_core(), core);
        assert_eq!(PlaybackShortcuts::from(core.clone()), local);
        assert!(
            local
                .describe()
                .contains(&core.display_bindings(app_service_core::PlaybackAction::TogglePlayback))
        );
        assert_eq!(local.config_pairs().len(), core.config_pairs().len());
        let typed = ShortcutKey::new(
            "space",
            KeyModifiers {
                shift: true,
                ..KeyModifiers::NONE
            },
        );
        assert_eq!(
            local.action_for_key(&typed).map(PlaybackAction::to_core),
            core.action_for_key(&typed)
        );
    }

    fn shortcuts() -> PlaybackShortcuts {
        PlaybackShortcuts::default()
    }
}
