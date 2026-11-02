use crate::capture_protocol::Source;
use std::path::{Path, PathBuf};

#[path = "runtime_paths.rs"]
mod runtime_paths;
pub use runtime_paths::rerun_app;
use runtime_paths::{SOURCE_ROOT, resources_for};

pub fn native_worker_for(executable: &Path) -> Option<PathBuf> {
    executable
        .parent()
        .map(|directory| directory.join("capture_native"))
}

pub fn native_replay_worker_for(executable: &Path) -> Option<PathBuf> {
    executable
        .parent()
        .map(|directory| directory.join("capture_replay"))
}

pub fn native_replay_worker() -> PathBuf {
    if let Ok(executable) = std::env::current_exe()
        && let Some(sidecar) = native_replay_worker_for(&executable)
        && sidecar.is_file()
    {
        return sidecar;
    }
    PathBuf::from(SOURCE_ROOT)
        .join("target")
        .join("debug")
        .join("capture_replay")
}

pub fn native_events_cli_for(executable: &Path) -> Option<PathBuf> {
    executable
        .parent()
        .map(|directory| directory.join("prophesee-events"))
}

pub fn native_worker() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|executable| native_worker_for(&executable))
        .filter(|sidecar| sidecar.is_file())
        .unwrap_or_else(|| {
            PathBuf::from(SOURCE_ROOT)
                .join("target")
                .join("debug")
                .join("capture_native")
        })
}

pub fn native_events_cli() -> PathBuf {
    if let Ok(executable) = std::env::current_exe()
        && let Some(sidecar) = native_events_cli_for(&executable)
        && (resources_for(&executable).is_some() || sidecar.is_file())
    {
        return sidecar;
    }
    PathBuf::from(SOURCE_ROOT)
        .join("target")
        .join("debug")
        .join("prophesee-events")
}

pub fn program_for(source: Source) -> PathBuf {
    match source {
        Source::Camera => native_worker(),
        Source::Replay | Source::Synthetic => native_replay_worker(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relocated_bundle_resources_follow_executable() {
        assert_eq!(
            resources_for(Path::new(
                "/Applications/Moved Capture.app/Contents/MacOS/prophesee-gpui"
            )),
            Some(PathBuf::from(
                "/Applications/Moved Capture.app/Contents/Resources"
            ))
        );
    }

    #[test]
    fn relocated_bundle_replay_worker_follows_application_executable() {
        assert_eq!(
            native_replay_worker_for(Path::new(
                "/Applications/Moved Capture.app/Contents/MacOS/prophesee-gpui"
            )),
            Some(PathBuf::from(
                "/Applications/Moved Capture.app/Contents/MacOS/capture_replay"
            ))
        );
    }

    #[test]
    fn development_binary_is_not_a_bundle() {
        assert_eq!(
            resources_for(Path::new("/workspace/target/debug/prophesee-gpui")),
            None
        );
    }

    #[test]
    fn relocated_bundle_event_cli_sibling_follows_application_executable() {
        assert_eq!(
            native_events_cli_for(Path::new(
                "/Applications/Moved Capture.app/Contents/MacOS/prophesee-gpui"
            )),
            Some(PathBuf::from(
                "/Applications/Moved Capture.app/Contents/MacOS/prophesee-events"
            ))
        );
        let executable = std::env::current_exe().expect("test executable");
        let sibling = native_events_cli_for(&executable).expect("event CLI sibling");
        if sibling.is_file() || resources_for(&executable).is_some() {
            assert_eq!(native_events_cli(), sibling);
        } else {
            assert_eq!(
                native_events_cli(),
                PathBuf::from(SOURCE_ROOT)
                    .join("target")
                    .join("debug")
                    .join("prophesee-events")
            );
        }
    }
}
