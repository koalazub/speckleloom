use std::{
    env,
    path::{Path, PathBuf},
};

const LIBRARY: &str = "PropheseeAppKitBridge";
const FRAMEWORKS_RPATH: &str = "@executable_path/../Frameworks";

pub fn link(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let configured = env::var_os("PROPHESEE_APPKIT_BRIDGE_LIBRARY").map(PathBuf::from);
    let directory = configured.unwrap_or_else(|| root.join("tools/appkit-bridge/.build/release"));
    let library = directory.join(format!("lib{LIBRARY}.dylib"));
    if !library.is_file() {
        println!(
            "cargo:warning={} is missing; run `just swift-appkit-build` before linking prophesee-capture",
            library.display()
        );
    }
    println!("cargo:rustc-link-search=native={}", directory.display());
    println!("cargo:rustc-link-lib=dylib={LIBRARY}");
    println!("cargo:rustc-link-arg=-Wl,-rpath,{FRAMEWORKS_RPATH}");
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", directory.display());
    println!("cargo:rerun-if-env-changed=PROPHESEE_APPKIT_BRIDGE_LIBRARY");
    println!("cargo:rerun-if-changed={}", library.display());
    Ok(())
}
