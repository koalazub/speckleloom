use std::{env, path::PathBuf};

#[path = "build_support/appkit_bridge.rs"]
mod appkit_bridge;

fn main() {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let root = manifest.canonicalize().expect("resolve project root");
    appkit_bridge::link(&root);
}
