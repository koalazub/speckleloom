use std::path::{Path, PathBuf};

#[cfg(debug_assertions)]
pub(crate) const SOURCE_ROOT: &str = match option_env!("PROPHESEE_SOURCE_ROOT") {
    Some(root) => root,
    None => env!("CARGO_MANIFEST_DIR"),
};

#[cfg(not(debug_assertions))]
pub(crate) const SOURCE_ROOT: &str = ".";

pub(crate) fn resources_for(executable: &Path) -> Option<PathBuf> {
    let macos = executable.parent()?;
    let contents = macos.parent()?;
    if macos.file_name()? == "MacOS" && contents.file_name()? == "Contents" {
        Some(contents.join("Resources"))
    } else {
        None
    }
}

pub fn rerun_app() -> PathBuf {
    if let Some(resources) = std::env::current_exe()
        .ok()
        .and_then(|executable| resources_for(&executable))
    {
        let bundled = resources.join("Rerun.app");
        if bundled.is_dir() {
            return bundled;
        }
    }
    std::env::var_os("PROPHESEE_RERUN_APP")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(SOURCE_ROOT)
                .join("result/Applications/Prophesee Capture.app/Contents/Resources/Rerun.app")
        })
}
