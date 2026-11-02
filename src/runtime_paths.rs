use std::path::{Path, PathBuf};

pub(crate) const SOURCE_ROOT: &str = match option_env!("PROPHESEE_SOURCE_ROOT") {
    Some(root) => root,
    None => env!("CARGO_MANIFEST_DIR"),
};

pub(crate) fn resources_for(executable: &Path) -> Option<PathBuf> {
    let macos = executable.parent()?;
    let contents = macos.parent()?;
    if macos.file_name()? == "MacOS" && contents.file_name()? == "Contents" {
        Some(contents.join("Resources"))
    } else {
        None
    }
}

pub fn python() -> PathBuf {
    if let Some(resources) = std::env::current_exe()
        .ok()
        .and_then(|executable| resources_for(&executable))
    {
        return resources.join("python/bin/python3");
    }
    PathBuf::from(SOURCE_ROOT).join(".venv/bin/python")
}

pub fn rerun_app() -> PathBuf {
    if let Some(application) = option_env!("PROPHESEE_RERUN_APP") {
        return PathBuf::from(application);
    }
    python()
        .parent()
        .and_then(Path::parent)
        .expect("application interpreter has a runtime prefix")
        .join("lib/python3.13/site-packages/rerun_sdk/rerun_cli/Rerun.app")
}
