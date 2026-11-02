use std::path::{Path, PathBuf};

pub fn session_stem(directory: &Path, timestamp: std::time::Duration) -> PathBuf {
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    directory.join(format!(
        "capture-{}-{:09}-{}-{sequence}",
        timestamp.as_secs(),
        timestamp.subsec_nanos(),
        std::process::id()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_instant_sessions_have_distinct_paths() {
        let time = std::time::Duration::from_secs(7);
        assert_ne!(
            session_stem(Path::new("events"), time),
            session_stem(Path::new("events"), time)
        );
    }
}
