use gpui::{KeybindingKeystroke, Keystroke, OperatingSystem};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PlaybackAction {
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

pub const PLAYBACK_ACTIONS: [PlaybackAction; 15] = [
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
    pub fn label(self) -> &'static str {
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

    pub fn description(self) -> &'static str {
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

    pub fn config_key(self) -> &'static str {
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

    pub fn from_config_key(value: &str) -> Option<Self> {
        PLAYBACK_ACTIONS
            .into_iter()
            .find(|action| action.config_key() == value)
    }

    fn index(self) -> usize {
        PLAYBACK_ACTIONS
            .into_iter()
            .position(|action| action == self)
            .expect("playback action is listed")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaybackShortcuts {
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
    pub fn bindings(&self, action: PlaybackAction) -> &[String] {
        &self.bindings[action.index()]
    }

    pub fn set_bindings(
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

    pub fn replace(&mut self, action: PlaybackAction, binding: &str) -> Result<(), String> {
        self.set_bindings(action, vec![binding.to_owned()])
    }

    pub fn validate(&self) -> Result<(), String> {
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

    pub fn action_for(&self, keystroke: &Keystroke) -> Option<PlaybackAction> {
        let modifiers = keystroke.modifiers;
        let key = normalized_key(&keystroke.key);
        PLAYBACK_ACTIONS.into_iter().find(|action| {
            self.bindings(*action).iter().any(|binding| {
                parse_binding(binding).is_some_and(|parsed| {
                    normalized_key(&parsed.key) == key && parsed.modifiers == modifiers
                })
            })
        })
    }

    pub fn display_bindings(&self, action: PlaybackAction) -> String {
        self.bindings(action)
            .iter()
            .map(|binding| binding_label(binding))
            .collect::<Vec<_>>()
            .join(" or ")
    }

    pub fn describe(&self) -> String {
        format!(
            "{} toggles playback; {} and {} seek 5 seconds; {} and {} seek 10 seconds; {} and {} step events; {} and {} jump to the ends; {} sets In, {} sets Out, {} clears the range and {} toggles loop playback. Shortcuts are configurable in Settings.",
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

    pub fn config_pairs(&self) -> Vec<(String, String)> {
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

pub fn normalize_binding(value: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("Enter a shortcut.".into());
    }
    let keystroke = Keystroke::parse_with_os(trimmed, OperatingSystem::Mac)
        .map_err(|error| error.to_string())?;
    if is_modifier_key(&keystroke.key) {
        return Err("Add a non-modifier key to the shortcut.".into());
    }
    if !valid_key(&keystroke.key) {
        return Err(format!(
            "{} is not a supported shortcut key.",
            keystroke.key
        ));
    }
    Ok(config_binding(&keystroke))
}

fn valid_key(key: &str) -> bool {
    key.chars().count() == 1
        || matches!(
            key,
            "space"
                | "tab"
                | "enter"
                | "escape"
                | "backspace"
                | "delete"
                | "insert"
                | "home"
                | "end"
                | "pageup"
                | "pagedown"
                | "up"
                | "down"
                | "left"
                | "right"
        )
        || key
            .strip_prefix('f')
            .and_then(|number| number.parse::<u8>().ok())
            .is_some_and(|number| (1..=35).contains(&number))
}

pub fn binding_label(value: &str) -> String {
    let Some(keystroke) = parse_binding(value) else {
        return value.to_owned();
    };
    let display = KeybindingKeystroke::from_keystroke(keystroke.clone())
        .display(OperatingSystem::Mac)
        .to_string();
    if keystroke.key == "space" {
        display
            .strip_suffix("space")
            .map_or(display.clone(), |prefix| format!("{prefix}Space"))
    } else {
        display
    }
}

pub fn keystroke_binding(keystroke: &Keystroke) -> String {
    config_binding(keystroke)
}

pub fn is_modifier_key(key: &str) -> bool {
    matches!(
        key,
        "shift" | "control" | "alt" | "cmd" | "super" | "win" | "fn"
    )
}

fn parse_binding(value: &str) -> Option<Keystroke> {
    Keystroke::parse_with_os(value, OperatingSystem::Mac).ok()
}

fn normalized_key(key: &str) -> String {
    if key == " " {
        "space".to_owned()
    } else {
        key.to_ascii_lowercase()
    }
}

fn config_binding(keystroke: &Keystroke) -> String {
    let mut parts = Vec::new();
    let modifiers = keystroke.modifiers;
    if modifiers.control {
        parts.push("ctrl".to_owned());
    }
    if modifiers.alt {
        parts.push("alt".to_owned());
    }
    if modifiers.shift {
        parts.push("shift".to_owned());
    }
    if modifiers.platform {
        parts.push("cmd".to_owned());
    }
    if modifiers.function {
        parts.push("fn".to_owned());
    }
    parts.push(normalized_key(&keystroke.key));
    parts.join("-")
}

#[cfg(test)]
mod tests {
    use super::{
        PLAYBACK_ACTIONS, PlaybackAction, PlaybackShortcuts, binding_label, keystroke_binding,
        normalize_binding,
    };
    use gpui::{Keystroke, Modifiers, OperatingSystem};

    fn key(value: &str) -> Keystroke {
        Keystroke::parse_with_os(value, OperatingSystem::Mac).unwrap()
    }

    #[test]
    fn youtube_defaults_cover_toggle_seek_step_and_speed() {
        let shortcuts = PlaybackShortcuts::default();
        assert_eq!(
            shortcuts.bindings(PlaybackAction::TogglePlayback),
            ["space", "k"]
        );
        assert_eq!(shortcuts.bindings(PlaybackAction::SeekBackward), ["left"]);
        assert_eq!(shortcuts.bindings(PlaybackAction::SeekForward), ["right"]);
        assert_eq!(shortcuts.bindings(PlaybackAction::SeekBackwardLong), ["j"]);
        assert_eq!(shortcuts.bindings(PlaybackAction::SeekForwardLong), ["l"]);
        assert_eq!(shortcuts.bindings(PlaybackAction::StepBackward), [","]);
        assert_eq!(shortcuts.bindings(PlaybackAction::StepForward), ["."]);
        assert_eq!(shortcuts.bindings(PlaybackAction::JumpStart), ["home"]);
        assert_eq!(shortcuts.bindings(PlaybackAction::JumpEnd), ["end"]);
        assert_eq!(shortcuts.bindings(PlaybackAction::ToggleLoop), ["shift-l"]);
        assert_eq!(shortcuts.bindings(PlaybackAction::SetInPoint), ["i"]);
        assert_eq!(shortcuts.bindings(PlaybackAction::SetOutPoint), ["o"]);
        assert_eq!(shortcuts.bindings(PlaybackAction::ClearRange), ["shift-o"]);
        assert_eq!(
            shortcuts.action_for(&key("shift-l")),
            Some(PlaybackAction::ToggleLoop)
        );
        assert_eq!(
            shortcuts.action_for(&key("i")),
            Some(PlaybackAction::SetInPoint)
        );
        assert_eq!(
            shortcuts.action_for(&key("space")),
            Some(PlaybackAction::TogglePlayback)
        );
        assert_eq!(
            shortcuts.action_for(&key("k")),
            Some(PlaybackAction::TogglePlayback)
        );
        assert_eq!(
            shortcuts.action_for(&key("left")),
            Some(PlaybackAction::SeekBackward)
        );
        assert_eq!(
            shortcuts.action_for(&key("l")),
            Some(PlaybackAction::SeekForwardLong)
        );
        assert_eq!(
            shortcuts.action_for(&key(",")),
            Some(PlaybackAction::StepBackward)
        );
        assert_eq!(
            shortcuts.action_for(&key("<")),
            Some(PlaybackAction::SpeedDown)
        );
    }

    #[test]
    fn bindings_can_be_replaced_and_conflicts_are_rejected() {
        let mut shortcuts = PlaybackShortcuts::default();
        shortcuts
            .replace(PlaybackAction::TogglePlayback, "shift-space")
            .unwrap();
        assert_eq!(
            shortcuts.action_for(&key("shift-space")),
            Some(PlaybackAction::TogglePlayback)
        );
        assert_eq!(shortcuts.action_for(&key("space")), None);
        assert!(
            shortcuts
                .replace(PlaybackAction::TogglePlayback, "left")
                .unwrap_err()
                .contains("assigned more than once")
        );
        assert!(normalize_binding("not a shortcut").is_err());
        assert_eq!(keystroke_binding(&key("space")), "space");
        assert_eq!(binding_label("shift-space"), "⇧Space");
        assert_eq!(binding_label("space"), "Space");
        assert_eq!(PLAYBACK_ACTIONS.len(), 15);
    }

    #[test]
    fn empty_and_duplicate_configuration_is_invalid() {
        let mut shortcuts = PlaybackShortcuts::default();
        shortcuts
            .set_bindings(PlaybackAction::SeekBackward, Vec::new())
            .unwrap_err();
        let mut duplicate = shortcuts.clone();
        duplicate
            .replace(PlaybackAction::JumpStart, "j")
            .unwrap_err();
        assert!(duplicate.validate().is_ok());
        let mut custom = shortcuts.clone();
        custom
            .set_bindings(
                PlaybackAction::TogglePlayback,
                vec!["space".into(), "shift-space".into()],
            )
            .unwrap();
        assert_eq!(custom.bindings(PlaybackAction::TogglePlayback).len(), 2);
        assert_eq!(
            custom.action_for(&Keystroke {
                modifiers: Modifiers::shift(),
                key: "space".into(),
                key_char: Some(" ".into()),
            }),
            Some(PlaybackAction::TogglePlayback)
        );
    }
}
