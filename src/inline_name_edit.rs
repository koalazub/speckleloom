use crate::context_text_input::ContextTextInput;
use gpui::{Entity, Subscription};

mod model;

pub(crate) use model::{
    InlineNameEditState, InlineNameTarget, display_file_name, resolve_pending_destination,
    resolve_rename_destination, same_file, stem_byte_range,
};

pub(crate) struct InlineNameSession {
    pub(crate) input: Entity<ContextTextInput>,
    pub(crate) _subscriptions: Vec<Subscription>,
}
