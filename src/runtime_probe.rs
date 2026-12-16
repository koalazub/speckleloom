#[cfg(any(test, feature = "test-support"))]
mod evidence;
#[cfg(any(test, feature = "test-support"))]
mod request;
#[cfg(any(test, feature = "test-support"))]
mod watcher;

#[cfg(any(test, feature = "test-support"))]
pub(crate) use watcher::{enabled, notify, start};

#[cfg(not(any(test, feature = "test-support")))]
pub(crate) fn enabled() -> bool {
    false
}

#[cfg(not(any(test, feature = "test-support")))]
pub(crate) fn notify() {}

#[cfg(not(any(test, feature = "test-support")))]
pub(crate) fn start(_window: &gpui::Window, _cx: &mut gpui::Context<'_, crate::CaptureWindow>) {}
