use std::{env, error::Error, path::PathBuf};

#[path = "../../build_support/flatbuffers_codegen.rs"]
mod flatbuffers_codegen;

fn main() -> Result<(), Box<dyn Error>> {
    let manifest =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").ok_or("CARGO_MANIFEST_DIR is not set")?);
    let output = PathBuf::from(env::var_os("OUT_DIR").ok_or("OUT_DIR is not set")?);
    let root = manifest.join("../..").canonicalize()?;
    flatbuffers_codegen::generate_rust(&root, &output)?;
    Ok(())
}
