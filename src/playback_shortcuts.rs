use gpui::Keystroke;

mod binding;
mod model;

#[cfg(test)]
pub(crate) use binding::normalize_binding;
pub(crate) use binding::{KeyModifiers, ShortcutKey, binding_label, is_modifier_key};
pub(crate) use model::{PLAYBACK_ACTIONS, PlaybackAction, PlaybackShortcuts};

pub(crate) fn keystroke_binding(keystroke: &Keystroke) -> String {
    let modifiers = KeyModifiers {
        control: keystroke.modifiers.control,
        alt: keystroke.modifiers.alt,
        shift: keystroke.modifiers.shift,
        platform: keystroke.modifiers.platform,
        function: keystroke.modifiers.function,
    };
    ShortcutKey::new(&keystroke.key, modifiers).config_binding()
}

impl PlaybackShortcuts {
    pub(crate) fn action_for(&self, keystroke: &Keystroke) -> Option<PlaybackAction> {
        let modifiers = KeyModifiers {
            control: keystroke.modifiers.control,
            alt: keystroke.modifiers.alt,
            shift: keystroke.modifiers.shift,
            platform: keystroke.modifiers.platform,
            function: keystroke.modifiers.function,
        };
        self.action_for_key(&ShortcutKey::new(&keystroke.key, modifiers))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PLAYBACK_ACTIONS, PlaybackAction, PlaybackShortcuts, binding_label, keystroke_binding,
        normalize_binding,
    };
    use gpui::{Keystroke, Modifiers, OperatingSystem};

    fn key(value: &str) -> Keystroke {
        Keystroke::parse_with_os(value, OperatingSystem::Mac)
            .expect("playback shortcut test operation")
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
            .expect("playback shortcut test operation");
        assert_eq!(
            shortcuts.action_for(&key("shift-space")),
            Some(PlaybackAction::TogglePlayback)
        );
        assert_eq!(shortcuts.action_for(&key("space")), None);
        assert!(
            shortcuts
                .replace(PlaybackAction::TogglePlayback, "left")
                .expect_err("conflicting binding must fail")
                .to_string()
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
            .expect("playback shortcut test operation");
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
