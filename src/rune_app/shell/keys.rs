use rune::{Key, KeyEvent, Tx};

use crate::rune_app::state::AppState;

use super::commands::{PlaybackShortcut, ShellCommand};
use super::model::ShellState;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaletteKey {
    Escape,
    Enter,
    Up,
    Down,
    Backspace,
    Tab,
    CloseCommand,
    Text(String),
    Other,
}

pub fn palette_key(event: &KeyEvent) -> PaletteKey {
    let command_modifier = event.mods.cmd || event.mods.ctrl || event.mods.alt || event.mods.logo;
    match &event.key {
        Key::Escape => PaletteKey::Escape,
        Key::Enter => PaletteKey::Enter,
        Key::Up => PaletteKey::Up,
        Key::Down => PaletteKey::Down,
        Key::Backspace | Key::Delete => PaletteKey::Backspace,
        Key::Tab => PaletteKey::Tab,
        Key::Command('k') => PaletteKey::CloseCommand,
        Key::Text(text) if command_modifier => {
            if event.is_command('k') {
                PaletteKey::CloseCommand
            } else {
                PaletteKey::Other
            }
        }
        Key::Text(text) => PaletteKey::Text(text.clone()),
        Key::Command(_) => PaletteKey::Other,
        _ => PaletteKey::Other,
    }
}

pub fn open_palette_shortcut(event: &KeyEvent) -> bool {
    if event.is_command('k') {
        return true;
    }
    if event.mods.cmd || event.mods.ctrl || event.mods.alt || event.mods.logo || event.mods.shift {
        return false;
    }
    match &event.key {
        Key::Text(text) => text == "/",
        _ => false,
    }
}

pub fn playback_shortcut_from_key(event: &KeyEvent) -> Option<PlaybackShortcut> {
    if event.mods.cmd || event.mods.ctrl || event.mods.alt || event.mods.logo {
        return None;
    }
    match &event.key {
        Key::Left => Some(PlaybackShortcut::SeekBackward),
        Key::Right => Some(PlaybackShortcut::SeekForward),
        Key::Home => Some(PlaybackShortcut::JumpStart),
        Key::End => Some(PlaybackShortcut::JumpEnd),
        Key::Text(text) => match text.as_str() {
            " " => Some(PlaybackShortcut::TogglePlayback),
            "," => Some(PlaybackShortcut::StepBackward),
            "." => Some(PlaybackShortcut::StepForward),
            "<" => Some(PlaybackShortcut::SpeedDown),
            ">" => Some(PlaybackShortcut::SpeedUp),
            "k" | "K" if !event.mods.shift => Some(PlaybackShortcut::TogglePlayback),
            "j" | "J" if !event.mods.shift => Some(PlaybackShortcut::SeekBackwardLong),
            "l" => Some(PlaybackShortcut::SeekForwardLong),
            "L" => Some(PlaybackShortcut::ToggleLoop),
            "i" | "I" if !event.mods.shift => Some(PlaybackShortcut::SetInPoint),
            "o" => Some(PlaybackShortcut::SetOutPoint),
            "O" => Some(PlaybackShortcut::ClearRange),
            _ => None,
        },
        _ => None,
    }
}

impl ShellState {
    pub fn handle_key_event(&mut self, event: &KeyEvent) -> bool {
        if self.palette.open {
            match palette_key(event) {
                PaletteKey::Escape | PaletteKey::CloseCommand => {
                    self.palette.close();
                }
                PaletteKey::Up => {
                    let count = self.palette_entries().len();
                    self.palette.move_selection(-1, count);
                }
                PaletteKey::Down => {
                    let count = self.palette_entries().len();
                    self.palette.move_selection(1, count);
                }
                PaletteKey::Enter => {
                    let entries = self.palette_entries();
                    let action = self
                        .palette
                        .selected_entry(&entries)
                        .map(|entry| entry.action);
                    match action {
                        Some(action) => self.activate_palette_action(action),
                        None => self.palette.close(),
                    }
                }
                PaletteKey::Backspace => {
                    let mut query = self.palette.query.clone();
                    query.pop();
                    self.palette.set_query(query);
                }
                PaletteKey::Text(text) => {
                    let mut query = self.palette.query.clone();
                    for character in text.chars() {
                        if !character.is_control() {
                            query.push(character);
                        }
                    }
                    self.palette.set_query(query);
                }
                PaletteKey::Tab | PaletteKey::Other => {}
            }
            return true;
        }
        if self.rename.is_active() {
            return false;
        }
        if open_palette_shortcut(event) {
            self.palette.open();
            return true;
        }
        if matches!(event.key, Key::Escape) {
            if self.centre_drag_active() {
                self.cancel_centre_pane_drag();
                return true;
            }
            if self.layout.drag.is_some() {
                self.layout.finish_drag();
                return true;
            }
            if self.focus_view {
                self.exit_focus_view();
                return true;
            }
            return false;
        }
        if let Key::Text(text) = &event.key
            && !event.mods.cmd
            && !event.mods.ctrl
            && !event.mods.alt
            && !event.mods.logo
            && text.eq_ignore_ascii_case("c")
        {
            self.cycle_centre_view();
            return true;
        }
        if self.is_replay_session()
            && let Some(shortcut) = playback_shortcut_from_key(event)
        {
            self.push_command(ShellCommand::ReplayPlaybackShortcut { shortcut });
            return true;
        }
        false
    }
}

pub fn on_key(app: &mut AppState, event: &KeyEvent, tx: &mut Tx) -> bool {
    let palette_before = app.shell.palette.open;
    let handled = app.shell.handle_key_event(event);
    let palette_after = app.shell.palette.open;
    if palette_before != palette_after {
        tx.focus_when_shown("capture-shell-root", false);
    }
    handled
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rune_app::shell::centre::{CentrePaneKind, CentreView};
    use crate::rune_app::shell::commands::{
        CaptureSource, CloseIntent, RecordingRenameTarget, SettingsGroup,
    };
    use crate::rune_app::shell::model::{CaptureSourceMode, ReplayCompletionNotice, ShellError};
    use rune::{Key, KeyEvent, Mods};

    fn text(value: &str) -> KeyEvent {
        KeyEvent {
            key: Key::Text(value.to_owned()),
            mods: Mods::NONE,
        }
    }

    fn key(key: Key, mods: Mods) -> KeyEvent {
        KeyEvent { key, mods }
    }

    fn replay_shell() -> ShellState {
        let mut shell = ShellState::default();
        shell.source_mode = CaptureSourceMode::Replay {
            selected: CaptureSource::Replay,
            completion: ReplayCompletionNotice::Pending,
        };
        shell
    }

    #[test]
    fn palette_shortcuts_match_slash_and_command_k() {
        assert!(open_palette_shortcut(&text("/")));
        assert!(!open_palette_shortcut(&text("?")));
        assert!(!open_palette_shortcut(&key(
            Key::Text("/".into()),
            Mods::SHIFT
        )));
        assert!(!open_palette_shortcut(&key(
            Key::Text("/".into()),
            Mods::CTRL
        )));
        assert!(open_palette_shortcut(&key(Key::Command('k'), Mods::CMD)));
        assert!(!open_palette_shortcut(&text("k")));
    }

    #[test]
    fn playback_shortcut_mapping_covers_defaults_and_ignores_command_modifiers() {
        assert_eq!(
            playback_shortcut_from_key(&text(" ")),
            Some(PlaybackShortcut::TogglePlayback)
        );
        assert_eq!(
            playback_shortcut_from_key(&text("k")),
            Some(PlaybackShortcut::TogglePlayback)
        );
        assert_eq!(
            playback_shortcut_from_key(&key(Key::Left, Mods::NONE)),
            Some(PlaybackShortcut::SeekBackward)
        );
        assert_eq!(
            playback_shortcut_from_key(&key(Key::Right, Mods::NONE)),
            Some(PlaybackShortcut::SeekForward)
        );
        assert_eq!(
            playback_shortcut_from_key(&text("j")),
            Some(PlaybackShortcut::SeekBackwardLong)
        );
        assert_eq!(
            playback_shortcut_from_key(&text("l")),
            Some(PlaybackShortcut::SeekForwardLong)
        );
        assert_eq!(
            playback_shortcut_from_key(&text("L")),
            Some(PlaybackShortcut::ToggleLoop)
        );
        assert_eq!(
            playback_shortcut_from_key(&text("o")),
            Some(PlaybackShortcut::SetOutPoint)
        );
        assert_eq!(
            playback_shortcut_from_key(&text("O")),
            Some(PlaybackShortcut::ClearRange)
        );
        assert_eq!(
            playback_shortcut_from_key(&text("<")),
            Some(PlaybackShortcut::SpeedDown)
        );
        assert_eq!(
            playback_shortcut_from_key(&text(">")),
            Some(PlaybackShortcut::SpeedUp)
        );
        assert_eq!(playback_shortcut_from_key(&text("z")), None);
        assert_eq!(playback_shortcut_from_key(&key(Key::Left, Mods::CMD)), None);
    }

    #[test]
    fn palette_typing_filtering_selection_and_activation_work() -> Result<(), String> {
        let mut shell = ShellState::default();
        if !shell.handle_key_event(&text("/")) {
            return Err("slash should open the palette".into());
        }
        if !shell.palette.open || !shell.palette.query.is_empty() {
            return Err("palette did not open with a clean query".into());
        }
        for character in ["s", "p", "l", "i", "t"] {
            if !shell.handle_key_event(&text(character)) {
                return Err("palette should consume typing".into());
            }
        }
        if shell.palette.query != "split" {
            return Err(format!(
                "unexpected palette query {:?}",
                shell.palette.query
            ));
        }
        if shell.palette_entries().len() != 1 {
            return Err("split query should match exactly one entry".into());
        }
        if !shell.handle_key_event(&key(Key::Enter, Mods::NONE)) {
            return Err("enter should activate the palette entry".into());
        }
        if shell.palette.open || shell.centre_view != CentreView::Split {
            return Err("palette activation did not apply the centre view".into());
        }
        shell.handle_key_event(&text("/"));
        shell.handle_key_event(&text("b"));
        if !shell.handle_key_event(&key(Key::Backspace, Mods::NONE)) {
            return Err("backspace should be consumed by the palette".into());
        }
        if !shell.palette.query.is_empty() {
            return Err("backspace did not clear the query".into());
        }
        shell.handle_key_event(&key(Key::Escape, Mods::NONE));
        if shell.palette.open {
            return Err("escape did not close the palette".into());
        }
        Ok(())
    }

    #[test]
    fn palette_settings_entry_emits_group_command_and_empty_enter_closes() -> Result<(), String> {
        let mut shell = ShellState::default();
        shell.handle_key_event(&key(Key::Command('k'), Mods::CMD));
        if !shell.palette.open {
            return Err("cmd-k should open the palette".into());
        }
        for character in ["s", "t", "a", "r", "t", "u", "p"] {
            shell.handle_key_event(&text(character));
        }
        shell.handle_key_event(&key(Key::Enter, Mods::NONE));
        let commands = shell.take_commands();
        if !matches!(
            commands.as_slice(),
            [ShellCommand::OpenSettings {
                group: Some(SettingsGroup::Startup)
            }]
        ) {
            return Err(format!("unexpected settings palette command {commands:?}"));
        }
        shell.handle_key_event(&text("/"));
        for character in ["z", "z", "z", "z"] {
            shell.handle_key_event(&text(character));
        }
        if !shell.palette_entries().is_empty() {
            return Err("nonsense query should have no entries".into());
        }
        shell.handle_key_event(&key(Key::Enter, Mods::NONE));
        if shell.palette.open {
            return Err("enter with no matches should close the palette".into());
        }
        Ok(())
    }

    #[test]
    fn palette_arrow_navigation_and_close_toggle() -> Result<(), String> {
        let mut shell = ShellState::default();
        shell.handle_key_event(&text("/"));
        shell.handle_key_event(&key(Key::Down, Mods::NONE));
        shell.handle_key_event(&key(Key::Down, Mods::NONE));
        if shell.palette.selected != 2 {
            return Err(format!("unexpected selection {}", shell.palette.selected));
        }
        shell.handle_key_event(&key(Key::Up, Mods::NONE));
        if shell.palette.selected != 1 {
            return Err("up did not move selection".into());
        }
        shell.handle_key_event(&text("/"));
        if shell.palette.query != "/" {
            return Err("typing slash inside the palette should edit the query".into());
        }
        shell.handle_key_event(&key(Key::Command('k'), Mods::CMD));
        if shell.palette.open {
            return Err("cmd-k should close an open palette".into());
        }
        Ok(())
    }

    #[test]
    fn focus_exit_drag_cancel_and_centre_cycle_shortcuts_are_typed() -> Result<(), String> {
        let mut shell = ShellState::default();
        shell.enter_focus_view();
        if !shell.handle_key_event(&key(Key::Escape, Mods::NONE)) || shell.focus_view {
            return Err("escape should exit focus view".into());
        }
        shell.add_centre_pane(CentrePaneKind::Contact);
        shell.begin_centre_pane_drag(CentrePaneKind::Events);
        if !shell.handle_key_event(&key(Key::Escape, Mods::NONE)) {
            return Err("escape should cancel an active pane drag before focus exit".into());
        }
        if shell.centre_drag_active() {
            return Err("centre drag should be cancelled".into());
        }
        let before = shell.centre_view;
        if !shell.handle_key_event(&text("c")) || shell.centre_view == before {
            return Err("c should cycle the centre view".into());
        }
        if shell.handle_key_event(&key(Key::Function(5), Mods::NONE)) {
            return Err("unclaimed keys must not be swallowed".into());
        }
        Ok(())
    }

    #[test]
    fn text_fields_keep_keys_and_replay_playback_shortcuts_push_commands() -> Result<(), String> {
        let mut shell = ShellState::default();
        shell.begin_next_recording_name();
        if shell.handle_key_event(&text("/")) {
            return Err("rename field must keep slash typing".into());
        }
        if shell.palette.open
            || !shell
                .rename
                .is_editing(RecordingRenameTarget::NextRecording)
        {
            return Err("rename field routing was disturbed".into());
        }
        let mut replay = replay_shell();
        if !replay.handle_key_event(&key(Key::Right, Mods::NONE)) {
            return Err("replay playback key was not handled".into());
        }
        let commands = replay.take_commands();
        if !matches!(
            commands.as_slice(),
            [ShellCommand::ReplayPlaybackShortcut {
                shortcut: PlaybackShortcut::SeekForward
            }]
        ) {
            return Err(format!("unexpected playback command {commands:?}"));
        }
        let mut live = ShellState::default();
        if live.handle_key_event(&key(Key::Right, Mods::NONE)) {
            return Err("live mode must not steal playback keys".into());
        }
        if !matches!(live.try_select_source(CaptureSource::Replay), Ok(())) {
            return Err("selection should succeed".into());
        }
        Ok(())
    }

    #[test]
    fn close_request_and_rename_errors_are_typed() -> Result<(), String> {
        let mut shell = ShellState::default();
        if !shell.request_close(CloseIntent::Window) {
            return Err("window close should start".into());
        }
        if !shell.close.blocks_actions() {
            return Err("closing should block actions".into());
        }
        if !matches!(
            shell.try_select_source(CaptureSource::Synthetic),
            Err(ShellError::Closing)
        ) {
            return Err("closing must reject source switching".into());
        }
        Ok(())
    }
}
