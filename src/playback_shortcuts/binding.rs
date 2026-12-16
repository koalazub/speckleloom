const KEYSTROKE_PARSE_EXPECTED_MESSAGE: &str = "Expected a sequence of modifiers (`ctrl`, `alt`, `shift`, `fn`, `cmd`, `super`, or `win`) followed by a key, separated by `-`.";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct KeyModifiers {
    pub(crate) control: bool,
    pub(crate) alt: bool,
    pub(crate) shift: bool,
    pub(crate) platform: bool,
    pub(crate) function: bool,
}

impl KeyModifiers {
    pub(crate) const NONE: Self = Self {
        control: false,
        alt: false,
        shift: false,
        platform: false,
        function: false,
    };
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ShortcutKey {
    key: String,
    modifiers: KeyModifiers,
}

impl ShortcutKey {
    pub(crate) fn new(key: &str, modifiers: KeyModifiers) -> Self {
        Self {
            key: key.to_owned(),
            modifiers,
        }
    }

    pub(crate) fn parse(source: &str) -> Result<Self, String> {
        let invalid =
            || format!("Invalid keystroke \"{source}\". {KEYSTROKE_PARSE_EXPECTED_MESSAGE}");
        let mut modifiers = KeyModifiers::NONE;
        let mut key = None;
        let mut components = source.split('-').peekable();
        while let Some(component) = components.next() {
            if component.eq_ignore_ascii_case("ctrl") {
                modifiers.control = true;
                continue;
            }
            if component.eq_ignore_ascii_case("alt") {
                modifiers.alt = true;
                continue;
            }
            if component.eq_ignore_ascii_case("shift") {
                modifiers.shift = true;
                continue;
            }
            if component.eq_ignore_ascii_case("fn") {
                modifiers.function = true;
                continue;
            }
            if component.eq_ignore_ascii_case("secondary") {
                modifiers.platform = true;
                continue;
            }
            if component.eq_ignore_ascii_case("cmd")
                || component.eq_ignore_ascii_case("super")
                || component.eq_ignore_ascii_case("win")
            {
                modifiers.platform = true;
                continue;
            }
            let mut key_str = component.to_owned();
            if let Some(next) = components.peek() {
                if next.is_empty() && source.ends_with('-') {
                    key = Some(String::from("-"));
                    break;
                } else if next.len() > 1 && next.starts_with('>') {
                    key = Some(key_str);
                    components.next();
                } else {
                    return Err(invalid());
                }
                continue;
            }
            if component.len() == 1 && component.as_bytes()[0].is_ascii_uppercase() {
                modifiers.shift = true;
                key_str.make_ascii_lowercase();
            } else {
                key_str.make_ascii_lowercase();
            }
            key = Some(key_str);
        }
        let key = key.or_else(|| {
            if modifiers.shift {
                modifiers.shift = false;
                Some("shift".to_owned())
            } else if modifiers.control {
                modifiers.control = false;
                Some("control".to_owned())
            } else if modifiers.alt {
                modifiers.alt = false;
                Some("alt".to_owned())
            } else if modifiers.platform {
                modifiers.platform = false;
                Some("platform".to_owned())
            } else if modifiers.function {
                modifiers.function = false;
                Some("function".to_owned())
            } else {
                None
            }
        });
        let key = key.ok_or_else(invalid)?;
        Ok(Self { key, modifiers })
    }

    pub(crate) fn matches(&self, typed: &ShortcutKey) -> bool {
        normalized_key(&self.key) == normalized_key(&typed.key) && self.modifiers == typed.modifiers
    }

    pub(crate) fn config_binding(&self) -> String {
        let mut parts = Vec::new();
        if self.modifiers.control {
            parts.push("ctrl".to_owned());
        }
        if self.modifiers.alt {
            parts.push("alt".to_owned());
        }
        if self.modifiers.shift {
            parts.push("shift".to_owned());
        }
        if self.modifiers.platform {
            parts.push("cmd".to_owned());
        }
        if self.modifiers.function {
            parts.push("fn".to_owned());
        }
        parts.push(normalized_key(&self.key));
        parts.join("-")
    }

    pub(crate) fn display_label(&self) -> String {
        let mut display = String::new();
        if self.modifiers.control {
            display.push('^');
        }
        if self.modifiers.alt {
            display.push('⌥');
        }
        if self.modifiers.platform {
            display.push('⌘');
        }
        if self.modifiers.shift {
            display.push('⇧');
        }
        display.push_str(&display_key(&self.key));
        if self.key == "space"
            && let Some(prefix) = display.strip_suffix("space")
        {
            return format!("{prefix}Space");
        }
        display
    }
}

fn display_key(key: &str) -> String {
    match key {
        "backspace" => "⌫".to_owned(),
        "up" => "↑".to_owned(),
        "down" => "↓".to_owned(),
        "left" => "←".to_owned(),
        "right" => "→".to_owned(),
        "tab" => "⇥".to_owned(),
        "escape" => "⎋".to_owned(),
        "shift" => "⇧".to_owned(),
        "control" => "⌃".to_owned(),
        "alt" => "⌥".to_owned(),
        "platform" => "⌘".to_owned(),
        key if key.len() == 1 => key
            .chars()
            .next()
            .map(|character| character.to_ascii_uppercase())
            .unwrap_or_default()
            .to_string(),
        key => key.to_owned(),
    }
}

pub(crate) fn normalize_binding(value: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("Enter a shortcut.".into());
    }
    let keystroke = ShortcutKey::parse(trimmed)?;
    if is_modifier_key(&keystroke.key) {
        return Err("Add a non-modifier key to the shortcut.".into());
    }
    if !valid_key(&keystroke.key) {
        return Err(format!(
            "{} is not a supported shortcut key.",
            keystroke.key
        ));
    }
    Ok(keystroke.config_binding())
}

pub(crate) fn binding_label(value: &str) -> String {
    match ShortcutKey::parse(value) {
        Ok(keystroke) => keystroke.display_label(),
        Err(_) => value.to_owned(),
    }
}

pub(crate) fn is_modifier_key(key: &str) -> bool {
    matches!(
        key,
        "shift" | "control" | "alt" | "cmd" | "super" | "win" | "fn"
    )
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

fn normalized_key(key: &str) -> String {
    if key == " " {
        "space".to_owned()
    } else {
        key.to_ascii_lowercase()
    }
}

#[cfg(test)]
mod tests {
    use super::{KeyModifiers, ShortcutKey, binding_label, is_modifier_key, normalize_binding};

    #[test]
    fn parses_modifier_order_and_normalizes_config_bindings() {
        assert_eq!(normalize_binding("shift-space").unwrap(), "shift-space");
        assert_eq!(normalize_binding(" CMD-Shift-A ").unwrap(), "shift-cmd-a");
        assert_eq!(normalize_binding("A").unwrap(), "shift-a");
        assert_eq!(normalize_binding("-").unwrap(), "-");
        assert_eq!(normalize_binding("f12").unwrap(), "f12");
        assert!(normalize_binding("").is_err());
        assert!(normalize_binding("shift").is_err());
        assert!(normalize_binding("not a shortcut").is_err());
    }

    #[test]
    fn matches_keys_and_modifiers_without_gpui_types() {
        let shift_space = ShortcutKey::parse("shift-space").unwrap();
        let typed = ShortcutKey::new(
            "space",
            KeyModifiers {
                shift: true,
                ..KeyModifiers::NONE
            },
        );
        assert!(shift_space.matches(&typed));
        assert!(!shift_space.matches(&ShortcutKey::new("space", KeyModifiers::NONE)));
        assert_eq!(shift_space.display_label(), "⇧Space");
        assert_eq!(binding_label("space"), "Space");
        assert_eq!(binding_label("left"), "←");
        assert_eq!(binding_label("cmd-,"), "⌘,");
        assert_eq!(binding_label("not a shortcut"), "not a shortcut");
        assert!(is_modifier_key("shift"));
        assert!(!is_modifier_key("space"));
    }
}
