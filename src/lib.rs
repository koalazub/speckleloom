#![recursion_limit = "256"]

pub mod rune_app;
pub mod rune_ui;

pub mod agent_bridge;
pub mod backend_paths;
pub mod camera_discovery;
pub mod capture_protocol;
pub mod command_state;
pub mod display_capabilities;
pub mod hardware_requirements;
pub mod mcp_server;
pub mod native_event_job;
pub(crate) mod native_termination;
pub(crate) mod native_usb;
pub mod needle_model;
pub mod output_folder;
pub mod piezo_graph;
#[path = "rune_compat/playback_shortcuts.rs"]
pub(crate) mod playback_shortcuts;
pub mod process_supervisor;
#[path = "rune_compat/replay_analysis.rs"]
pub(crate) mod replay_analysis;
#[path = "rune_compat/replay_analysis_ui.rs"]
pub(crate) mod replay_analysis_ui;
pub mod replay_analysis_wire;
pub mod replay_selection;
pub mod replay_worker_protocol;
pub mod rerun_link;
pub mod runtime_paths;
pub mod selection;
pub mod session_diagnostics;
#[path = "rune_compat/settings.rs"]
pub(crate) mod settings;
#[path = "rune_compat/ui_design.rs"]
pub(crate) mod ui_design;
pub mod unix_lifecycle;
pub mod voice_commands;

#[cfg(test)]
#[path = "rune_compat/recording_context_ui.rs"]
pub(crate) mod recording_context_ui;

#[cfg(test)]
pub(crate) fn test_child_binary() -> std::path::PathBuf {
    let current = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("could not locate current test executable for test_child: {error}");
            return std::path::PathBuf::from("test_child");
        }
    };
    if let Some(candidate) = current
        .ancestors()
        .map(|directory| directory.join("test_child"))
        .find(|candidate| candidate.is_file())
    {
        return candidate;
    }
    eprintln!(
        "test_child binary missing above {}. Run through just rust-test.",
        current.display()
    );
    std::path::PathBuf::from("test_child")
}

#[cfg(test)]
pub(crate) fn install_test_child(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;

    if let Err(error) = std::fs::copy(test_child_binary(), path) {
        eprintln!(
            "could not copy test_child fixture to {}: {error}",
            path.display()
        );
        return;
    }
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => {
            eprintln!(
                "could not stat test_child fixture {}: {error}",
                path.display()
            );
            return;
        }
    };
    let mut permissions = metadata.permissions();
    permissions.set_mode(0o755);
    if let Err(error) = std::fs::set_permissions(path, permissions) {
        eprintln!("could not mark test_child fixture executable: {error}");
    }
}
