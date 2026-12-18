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

fn bundled_rerun_app(executable: &Path, is_directory: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let bundled = resources_for(executable)?.join("Rerun.app");
    is_directory(&bundled).then_some(bundled)
}

fn configured_rerun_app(configured: Option<std::ffi::OsString>) -> PathBuf {
    configured.map_or_else(
        || {
            PathBuf::from(SOURCE_ROOT)
                .join("result/Applications/Prophesee Capture.app/Contents/Resources/Rerun.app")
        },
        PathBuf::from,
    )
}

pub fn rerun_app() -> PathBuf {
    let executable = match std::env::current_exe() {
        Ok(executable) => Some(executable),
        Err(error) => {
            eprintln!("could not resolve the application executable for Rerun lookup: {error}");
            None
        }
    };
    if let Some(bundled) = executable
        .as_deref()
        .and_then(|executable| bundled_rerun_app(executable, |path| path.is_dir()))
    {
        return bundled;
    }
    configured_rerun_app(std::env::var_os("PROPHESEE_RERUN_APP"))
}

#[cfg(test)]
mod tests {
    use super::{bundled_rerun_app, configured_rerun_app, resources_for};
    use std::{
        ffi::OsString,
        path::{Path, PathBuf},
    };

    #[test]
    fn bundled_rerun_app_follows_relocated_bundle_resources() {
        let executable =
            Path::new("/Applications/Moved Capture.app/Contents/MacOS/prophesee-capture");
        assert_eq!(
            bundled_rerun_app(executable, |path| {
                path == Path::new("/Applications/Moved Capture.app/Contents/Resources/Rerun.app")
            }),
            Some(PathBuf::from(
                "/Applications/Moved Capture.app/Contents/Resources/Rerun.app"
            ))
        );
        assert_eq!(bundled_rerun_app(executable, |_| false), None);
        assert_eq!(
            resources_for(executable),
            Some(PathBuf::from(
                "/Applications/Moved Capture.app/Contents/Resources"
            ))
        );
    }

    #[test]
    fn configured_rerun_app_prefers_the_explicit_override() {
        assert_eq!(
            configured_rerun_app(Some(OsString::from("/custom/Rerun.app"))),
            PathBuf::from("/custom/Rerun.app")
        );
        assert!(configured_rerun_app(None).ends_with("Rerun.app"));
    }
}
