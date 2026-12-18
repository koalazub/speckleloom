#[path = "../playback_shortcuts/binding.rs"]
pub mod binding;
#[path = "../playback_shortcuts/model.rs"]
pub mod model;

#[cfg(test)]
pub(crate) use binding::normalize_binding;
pub(crate) use binding::{KeyModifiers, ShortcutKey, binding_label, is_modifier_key};
pub(crate) use model::{
    PLAYBACK_ACTIONS, PlaybackAction, PlaybackShortcutError, PlaybackShortcuts,
};
