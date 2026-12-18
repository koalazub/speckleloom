#[cfg(test)]
pub(crate) use app_service_core::normalize_binding;
pub(crate) use app_service_core::{KeyModifiers, ShortcutKey, binding_label, is_modifier_key};

#[cfg(test)]
mod tests {
    use super::{KeyModifiers, ShortcutKey, binding_label, is_modifier_key, normalize_binding};

    #[test]
    fn parses_modifier_order_and_normalizes_config_bindings() {
        assert_eq!(
            normalize_binding("shift-space").expect("playback shortcut binding test operation"),
            "shift-space"
        );
        assert_eq!(
            normalize_binding(" CMD-Shift-A ").expect("playback shortcut binding test operation"),
            "shift-cmd-a"
        );
        assert_eq!(
            normalize_binding("A").expect("playback shortcut binding test operation"),
            "shift-a"
        );
        assert_eq!(
            normalize_binding("-").expect("playback shortcut binding test operation"),
            "-"
        );
        assert_eq!(
            normalize_binding("f12").expect("playback shortcut binding test operation"),
            "f12"
        );
        assert!(normalize_binding("").is_err());
        assert!(normalize_binding("shift").is_err());
        assert!(normalize_binding("not a shortcut").is_err());
    }

    #[test]
    fn matches_keys_and_modifiers_without_renderer_types() {
        let shift_space =
            ShortcutKey::parse("shift-space").expect("playback shortcut binding test operation");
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

    #[test]
    fn adapter_binding_types_are_the_shared_service_core_types() {
        assert_eq!(
            std::any::TypeId::of::<KeyModifiers>(),
            std::any::TypeId::of::<app_service_core::KeyModifiers>()
        );
        assert_eq!(
            std::any::TypeId::of::<ShortcutKey>(),
            std::any::TypeId::of::<app_service_core::ShortcutKey>()
        );
        assert_eq!(
            app_service_core::ShortcutKey::parse("cmd-shift-space")
                .expect("playback shortcut binding test operation")
                .config_binding(),
            normalize_binding("shift-super-space")
                .expect("playback shortcut binding test operation")
        );
    }
}
