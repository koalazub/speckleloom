use super::binding::{ShortcutKey, binding_label, normalize_binding};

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
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::TogglePlayback => "Play / pause",
            Self::SeekBackward => "Seek back 5 s",
            Self::SeekForward => "Seek forward 5 s",
            Self::SeekBackwardLong => "Seek back 10 s",
            Self::SeekForwardLong => "Seek forward 10 s",
            Self::StepBackward => "Step back one event",
            Self::StepForward => "Step forward one event",
            Self::JumpStart => "Jump to start",
            Self::JumpEnd => "Jump to end",
            Self::SpeedDown => "Slower playback",
            Self::SpeedUp => "Faster playback",
            Self::ToggleLoop => "Toggle loop playback",
            Self::SetInPoint => "Set loop In point",
            Self::SetOutPoint => "Set loop Out point",
            Self::ClearRange => "Clear loop range",
        }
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
        match self {
            Self::TogglePlayback => "toggle_playback",
            Self::SeekBackward => "seek_backward",
            Self::SeekForward => "seek_forward",
            Self::SeekBackwardLong => "seek_backward_long",
            Self::SeekForwardLong => "seek_forward_long",
            Self::StepBackward => "step_backward",
            Self::StepForward => "step_forward",
            Self::JumpStart => "jump_start",
            Self::JumpEnd => "jump_end",
            Self::SpeedDown => "speed_down",
            Self::SpeedUp => "speed_up",
            Self::ToggleLoop => "toggle_loop",
            Self::SetInPoint => "set_in_point",
            Self::SetOutPoint => "set_out_point",
            Self::ClearRange => "clear_range",
        }
    }

    pub(crate) fn from_config_key(value: &str) -> Option<Self> {
        PLAYBACK_ACTIONS
            .into_iter()
            .find(|action| action.config_key() == value)
    }

    pub(crate) fn index(self) -> usize {
        match self {
            Self::TogglePlayback => 0,
            Self::SeekBackward => 1,
            Self::SeekForward => 2,
            Self::SeekBackwardLong => 3,
            Self::SeekForwardLong => 4,
            Self::StepBackward => 5,
            Self::StepForward => 6,
            Self::JumpStart => 7,
            Self::JumpEnd => 8,
            Self::SpeedDown => 9,
            Self::SpeedUp => 10,
            Self::ToggleLoop => 11,
            Self::SetInPoint => 12,
            Self::SetOutPoint => 13,
            Self::ClearRange => 14,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlaybackShortcuts {
    bindings: [Vec<String>; PLAYBACK_ACTIONS.len()],
}

impl Default for PlaybackShortcuts {
    fn default() -> Self {
        let mut bindings = std::array::from_fn(|_| Vec::new());
        bindings[PlaybackAction::TogglePlayback.index()] = vec!["space".into(), "k".into()];
        bindings[PlaybackAction::SeekBackward.index()] = vec!["left".into()];
        bindings[PlaybackAction::SeekForward.index()] = vec!["right".into()];
        bindings[PlaybackAction::SeekBackwardLong.index()] = vec!["j".into()];
        bindings[PlaybackAction::SeekForwardLong.index()] = vec!["l".into()];
        bindings[PlaybackAction::StepBackward.index()] = vec![",".into()];
        bindings[PlaybackAction::StepForward.index()] = vec![".".into()];
        bindings[PlaybackAction::JumpStart.index()] = vec!["home".into()];
        bindings[PlaybackAction::JumpEnd.index()] = vec!["end".into()];
        bindings[PlaybackAction::SpeedDown.index()] = vec!["<".into()];
        bindings[PlaybackAction::SpeedUp.index()] = vec![">".into()];
        bindings[PlaybackAction::ToggleLoop.index()] = vec!["shift-l".into()];
        bindings[PlaybackAction::SetInPoint.index()] = vec!["i".into()];
        bindings[PlaybackAction::SetOutPoint.index()] = vec!["o".into()];
        bindings[PlaybackAction::ClearRange.index()] = vec!["shift-o".into()];
        Self { bindings }
    }
}

impl PlaybackShortcuts {
    pub(crate) fn bindings(&self, action: PlaybackAction) -> &[String] {
        &self.bindings[action.index()]
    }

    pub(crate) fn set_bindings(
        &mut self,
        action: PlaybackAction,
        bindings: Vec<String>,
    ) -> Result<(), String> {
        let mut candidate = self.clone();
        candidate.set_bindings_for_load(action, bindings)?;
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }

    pub(crate) fn set_bindings_for_load(
        &mut self,
        action: PlaybackAction,
        bindings: Vec<String>,
    ) -> Result<(), String> {
        let normalized = bindings
            .into_iter()
            .map(|binding| normalize_binding(&binding))
            .collect::<Result<Vec<_>, _>>()?;
        self.bindings[action.index()] = normalized;
        Ok(())
    }

    pub(crate) fn replace(&mut self, action: PlaybackAction, binding: &str) -> Result<(), String> {
        self.set_bindings(action, vec![binding.to_owned()])
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        let mut seen: Vec<(String, PlaybackAction)> = Vec::new();
        for action in PLAYBACK_ACTIONS {
            let bindings = self.bindings(action);
            if bindings.is_empty() {
                return Err(format!("{} needs a shortcut.", action.label()));
            }
            for binding in bindings {
                let normalized = normalize_binding(binding)?;
                if seen.iter().any(|(existing, _)| existing == &normalized) {
                    return Err(format!(
                        "{} is assigned more than once.",
                        binding_label(&normalized)
                    ));
                }
                seen.push((normalized, action));
            }
        }
        Ok(())
    }

    pub(crate) fn action_for_key(&self, typed: &ShortcutKey) -> Option<PlaybackAction> {
        PLAYBACK_ACTIONS.into_iter().find(|action| {
            self.bindings(*action).iter().any(|binding| {
                ShortcutKey::parse(binding).is_ok_and(|parsed| parsed.matches(typed))
            })
        })
    }

    pub(crate) fn display_bindings(&self, action: PlaybackAction) -> String {
        self.bindings(action)
            .iter()
            .map(|binding| binding_label(binding))
            .collect::<Vec<_>>()
            .join(" or ")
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
                    self.bindings(action).join(";"),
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
    fn matching_and_validation_run_without_gpui() {
        let mut shortcuts = PlaybackShortcuts::default();
        let space = ShortcutKey::new("space", KeyModifiers::NONE);
        assert_eq!(
            shortcuts.action_for_key(&space),
            Some(PlaybackAction::TogglePlayback)
        );
        shortcuts
            .replace(PlaybackAction::TogglePlayback, "shift-space")
            .unwrap();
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
}
