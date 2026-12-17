use rune::AppHandle;
use std::time::Duration;

pub(super) fn schedule_auto_quit<S: 'static>(handle: AppHandle<S>, delay_ms: u64) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(delay_ms));
        handle.quit();
    });
}

pub(super) fn native_window_quit_delay_ms() -> Option<u64> {
    if std::env::var("RUNE_SMOKE_NATIVE_WINDOW").ok().as_deref() != Some("1") {
        return None;
    }
    let delay = std::env::var("RUNE_SMOKE_QUIT_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(2000);
    Some(delay)
}
