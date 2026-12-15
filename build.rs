use std::{env, error::Error, path::PathBuf};

#[path = "build_support/appkit_bridge.rs"]
mod appkit_bridge;

fn main() -> Result<(), Box<dyn Error>> {
    let manifest =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").ok_or("CARGO_MANIFEST_DIR is not set")?);
    let root = manifest.canonicalize()?;
    appkit_bridge::link(&root)
}
