use app_service_core::{
    PlaybackAction as CorePlaybackAction, PlaybackShortcuts as CorePlaybackShortcuts,
};

use crate::playback_shortcuts::{KeyModifiers, PlaybackAction, PlaybackShortcuts, ShortcutKey};
use crate::rune_app::replay::ReplayUiError;

use rune::{Key, KeyEvent, Mods};

fn text_key_name(text: &str) -> Option<String> {
    if text == " " {
        return Some("space".to_owned());
    }
    let mut chars = text.chars();
    let first = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    Some(first.to_ascii_lowercase().to_string())
}

fn rune_key_name(key: &Key) -> Option<String> {
    match key {
        Key::Text(text) => text_key_name(text),
        Key::Enter => Some("enter".to_owned()),
        Key::Escape => Some("escape".to_owned()),
        Key::Backspace => Some("backspace".to_owned()),
        Key::Delete => Some("delete".to_owned()),
        Key::Insert => Some("insert".to_owned()),
        Key::Tab => Some("tab".to_owned()),
        Key::Home => Some("home".to_owned()),
        Key::End => Some("end".to_owned()),
        Key::PageUp => Some("pageup".to_owned()),
        Key::PageDown => Some("pagedown".to_owned()),
        Key::Up => Some("up".to_owned()),
        Key::Down => Some("down".to_owned()),
        Key::Left => Some("left".to_owned()),
        Key::Right => Some("right".to_owned()),
        Key::Command(character) => Some(character.to_ascii_lowercase().to_string()),
        Key::Function(number) => Some(format!("f{number}")),
        _ => None,
    }
}

fn shortcut_modifiers(mods: Mods, command_key: bool) -> KeyModifiers {
    KeyModifiers {
        control: mods.ctrl,
        alt: mods.alt,
        shift: mods.shift,
        platform: mods.cmd || mods.logo || command_key,
        function: false,
    }
}

pub fn shortcut_key_from_event(event: &KeyEvent) -> Option<ShortcutKey> {
    let name = rune_key_name(&event.key)?;
    let command_key = matches!(event.key, Key::Command(_));
    Some(ShortcutKey::new(
        &name,
        shortcut_modifiers(event.mods, command_key),
    ))
}

fn relaxed_shifted_key_from_event(event: &KeyEvent) -> Option<ShortcutKey> {
    if !event.mods.shift {
        return None;
    }
    let Key::Text(text) = &event.key else {
        return None;
    };
    let mut chars = text.chars();
    let character = chars.next()?;
    if chars.next().is_some() || character.is_alphanumeric() || character == ' ' {
        return None;
    }
    let mut modifiers = shortcut_modifiers(event.mods, false);
    modifiers.shift = false;
    Some(ShortcutKey::new(
        &character.to_ascii_lowercase().to_string(),
        modifiers,
    ))
}

pub fn action_for_key_event(
    shortcuts: &PlaybackShortcuts,
    event: &KeyEvent,
) -> Option<PlaybackAction> {
    let direct = shortcut_key_from_event(event).and_then(|typed| shortcuts.action_for_key(&typed));
    if direct.is_some() {
        return direct;
    }
    relaxed_shifted_key_from_event(event).and_then(|typed| shortcuts.action_for_key(&typed))
}

fn binding_list(value: &str) -> Vec<String> {
    if value.trim().is_empty() {
        return Vec::new();
    }
    value
        .split(';')
        .filter_map(|part| {
            let trimmed = part.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        })
        .collect()
}

pub fn load_shortcut_pairs(pairs: &[(String, String)]) -> Result<PlaybackShortcuts, ReplayUiError> {
    let mut core = CorePlaybackShortcuts::default();
    for (key, value) in pairs {
        let config_key = key
            .strip_prefix("shortcut.")
            .map_or(key.as_str(), |stripped| stripped);
        let Some(action) = CorePlaybackAction::from_config_key(config_key) else {
            continue;
        };
        core.set_bindings_for_load(action, binding_list(value))
            .map_err(|source| ReplayUiError::Shortcut { source })?;
    }
    core.validate()
        .map_err(|source| ReplayUiError::Shortcut { source })?;
    Ok(PlaybackShortcuts::from(core))
}

pub fn default_shortcut_bindings(action: PlaybackAction) -> Vec<String> {
    PlaybackShortcuts::default().bindings(action).to_vec()
}
