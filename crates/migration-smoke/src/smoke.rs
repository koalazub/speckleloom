pub(super) fn native_window_quit_delay_ms() -> Option<u64> {
    if std::env::var("RUNE_SMOKE_NATIVE_WINDOW").ok().as_deref() != Some("1") {
        return None;
    }
    let delay = std::env::var("RUNE_SMOKE_QUIT_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(5000);
    Some(delay)
}
