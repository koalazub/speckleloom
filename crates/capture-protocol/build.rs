use std::{env, path::PathBuf};

#[path = "../../build_support/flatbuffers_codegen.rs"]
mod flatbuffers_codegen;

fn main() {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let output = PathBuf::from(env::var_os("OUT_DIR").expect("out dir"));
    let root = manifest
        .join("../..")
        .canonicalize()
        .expect("resolve project root");
    flatbuffers_codegen::generate_rust(&root, &output);
}
