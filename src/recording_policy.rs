use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SessionTimestamp {
    unix_seconds: u64,
    unix_nanoseconds: u32,
}

impl SessionTimestamp {
    pub fn from_unix_duration(since_epoch: Duration) -> Self {
        Self {
            unix_seconds: since_epoch.as_secs(),
            unix_nanoseconds: since_epoch.subsec_nanos(),
        }
    }

    pub fn unix_seconds(self) -> u64 {
        self.unix_seconds
    }

    pub fn unix_nanoseconds(self) -> u32 {
        self.unix_nanoseconds
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionSequence(u64);

impl SessionSequence {
    pub fn new(value: u64) -> Self {
        Self(value)
    }

    pub fn value(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessId(u32);

impl ProcessId {
    pub fn new(value: u32) -> Self {
        Self(value)
    }

    pub fn current() -> Self {
        Self::new(std::process::id())
    }

    pub fn value(self) -> u32 {
        self.0
    }
}

pub fn session_file_name(
    timestamp: SessionTimestamp,
    process_id: ProcessId,
    sequence: SessionSequence,
) -> String {
    format!(
        "capture-{}-{:09}-{}-{}",
        timestamp.unix_seconds(),
        timestamp.unix_nanoseconds(),
        process_id.value(),
        sequence.value()
    )
}

pub fn session_path(
    directory: &Path,
    timestamp: SessionTimestamp,
    process_id: ProcessId,
    sequence: SessionSequence,
) -> PathBuf {
    directory.join(session_file_name(timestamp, process_id, sequence))
}

pub fn session_stem(directory: &Path, timestamp: Duration) -> PathBuf {
    session_path(
        directory,
        SessionTimestamp::from_unix_duration(timestamp),
        ProcessId::current(),
        SessionSequence::new(0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_sequences_produce_distinct_file_names_and_paths() {
        let time = SessionTimestamp::from_unix_duration(Duration::from_secs(7));
        let process = ProcessId::new(42);
        let first = session_path(Path::new("events"), time, process, SessionSequence::new(0));
        let second = session_path(Path::new("events"), time, process, SessionSequence::new(1));
        assert_ne!(first, second);
        assert_eq!(
            session_file_name(time, process, SessionSequence::new(0)),
            "capture-7-000000000-42-0"
        );
        assert_eq!(
            first.file_name().and_then(|name| name.to_str()),
            Some("capture-7-000000000-42-0")
        );
        assert_eq!(
            first.parent().expect("recording policy test operation"),
            Path::new("events")
        );
    }

    #[test]
    fn session_timestamp_preserves_unix_seconds_and_nanoseconds() {
        let time = SessionTimestamp::from_unix_duration(Duration::new(1_700_000_000, 123_456_789));
        assert_eq!(time.unix_seconds(), 1_700_000_000);
        assert_eq!(time.unix_nanoseconds(), 123_456_789);
        assert_eq!(
            session_file_name(time, ProcessId::new(1), SessionSequence::new(2)),
            "capture-1700000000-123456789-1-2"
        );
    }
}
