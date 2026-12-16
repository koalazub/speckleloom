use std::sync::atomic::{AtomicBool, Ordering};

const CANCELLED: &str = "export cancelled by Ctrl-C; incomplete output will be removed";

#[derive(Clone, Copy, Default)]
pub(crate) struct Cancellation<'a>(Option<&'a AtomicBool>);

impl<'a> Cancellation<'a> {
    pub(crate) fn none() -> Self {
        Self(None)
    }

    pub(crate) fn from_flag(flag: &'a AtomicBool) -> Self {
        Self(Some(flag))
    }

    pub(crate) fn is_cancelled(self) -> bool {
        self.0.is_some_and(|flag| flag.load(Ordering::SeqCst))
    }

    pub(crate) fn check(self) -> Result<(), String> {
        if self.is_cancelled() {
            Err(CANCELLED.into())
        } else {
            Ok(())
        }
    }
}
