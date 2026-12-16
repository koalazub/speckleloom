use crate::capture_protocol::Source;
use std::path::{Path, PathBuf};

#[path = "runtime_paths.rs"]
mod runtime_paths;
pub use runtime_paths::rerun_app;
use runtime_paths::{SOURCE_ROOT, resources_for};

fn sibling(executable: &Path, name: &str) -> Option<PathBuf> {
    executable.parent().map(|directory| directory.join(name))
}

fn development_binary(name: &str) -> PathBuf {
    PathBuf::from(SOURCE_ROOT)
        .join("target")
        .join("debug")
        .join(name)
}

fn resolve_sidecar(
    executable: Option<&Path>,
    name: &str,
    in_bundle: impl FnOnce(&Path) -> bool,
    is_file: impl Fn(&Path) -> bool,
) -> PathBuf {
    if let Some(executable) = executable
        && let Some(sidecar) = sibling(executable, name)
        && (in_bundle(executable) || is_file(&sidecar))
    {
        return sidecar;
    }
    development_binary(name)
}

pub fn native_replay_worker() -> PathBuf {
    let executable = std::env::current_exe().ok();
    resolve_sidecar(
        executable.as_deref(),
        "capture_replay",
        |_| false,
        |path| path.is_file(),
    )
}

pub fn native_worker() -> PathBuf {
    let executable = std::env::current_exe().ok();
    resolve_sidecar(
        executable.as_deref(),
        "capture_native",
        |_| false,
        |path| path.is_file(),
    )
}

pub fn native_events_cli() -> PathBuf {
    let executable = std::env::current_exe().ok();
    resolve_sidecar(
        executable.as_deref(),
        "prophesee-events",
        |path| resources_for(path).is_some(),
        |path| path.is_file(),
    )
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
            resolve_sidecar(
                Some(Path::new(
                    "/Applications/Moved Capture.app/Contents/MacOS/prophesee-gpui"
                )),
                "capture_replay",
                |_| false,
                |_| true,
            ),
            PathBuf::from("/Applications/Moved Capture.app/Contents/MacOS/capture_replay")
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
        let executable = Path::new("/Applications/Moved Capture.app/Contents/MacOS/prophesee-gpui");
        assert_eq!(
            resolve_sidecar(
                Some(executable),
                "prophesee-events",
                |path| resources_for(path).is_some(),
                |_| false,
            ),
            PathBuf::from("/Applications/Moved Capture.app/Contents/MacOS/prophesee-events")
        );
        let current = std::env::current_exe().expect("test executable");
        let expected = current
            .parent()
            .map(|directory| directory.join("prophesee-events"));
        let resolved = resolve_sidecar(
            Some(&current),
            "prophesee-events",
            |path| resources_for(path).is_some(),
            |path| path.is_file(),
        );
        if expected.as_ref().is_some_and(|sibling| sibling.is_file())
            || resources_for(&current).is_some()
        {
            assert_eq!(Some(resolved), expected);
        } else {
            assert_eq!(resolved, development_binary("prophesee-events"));
        }
    }

    #[test]
    fn pure_sidecar_resolution_uses_bundle_membership_or_existing_sibling() {
        let executable = Path::new("/bundle/Contents/MacOS/app");
        assert_eq!(
            resolve_sidecar(Some(executable), "worker", |_| true, |_| false),
            PathBuf::from("/bundle/Contents/MacOS/worker")
        );
        assert_eq!(
            resolve_sidecar(Some(executable), "worker", |_| false, |_| false),
            development_binary("worker")
        );
        assert_eq!(
            resolve_sidecar(
                Some(executable),
                "worker",
                |_| false,
                |path| { path == Path::new("/bundle/Contents/MacOS/worker") }
            ),
            PathBuf::from("/bundle/Contents/MacOS/worker")
        );
        assert_eq!(
            resolve_sidecar(None, "worker", |_| true, |_| true),
            development_binary("worker")
        );
    }
}
