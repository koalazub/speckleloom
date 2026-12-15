use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

struct Contract {
    version: String,
    schema: PathBuf,
    include_dirs: Vec<PathBuf>,
    rust_flags: Vec<String>,
}

fn relative_path(value: &str, field: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(value);
    if value.is_empty()
        || path.is_absolute()
        || path == Path::new(".")
        || path.components().any(|part| part == Component::ParentDir)
    {
        return Err(format!(
            "FlatBuffers contract path {field} must stay inside the repository"
        ));
    }
    Ok(path)
}

fn read_contract(root: &Path) -> Result<Contract, String> {
    let path = root.join("tools/flatbuffers-codegen.conf");
    let contents = fs::read_to_string(&path).map_err(|error| {
        format!(
            "read FlatBuffers codegen contract {}: {error}",
            path.display()
        )
    })?;
    let mut values = BTreeMap::new();
    for line in contents.lines().filter(|line| !line.trim().is_empty()) {
        let (key, value) = line
            .split_once('=')
            .ok_or("FlatBuffers contract lines must be key=value")?;
        if values
            .insert(key.trim().to_owned(), value.trim().to_owned())
            .is_some()
        {
            return Err(format!("duplicate FlatBuffers contract key {key}"));
        }
    }
    let expected = ["version", "schema", "include_dirs", "rust_flags"];
    if values.len() != expected.len() {
        return Err("FlatBuffers codegen contract has missing or unknown keys".into());
    }
    for key in expected {
        if !values.contains_key(key) {
            return Err(format!("missing FlatBuffers contract key {key}"));
        }
    }
    let version = values
        .remove("version")
        .ok_or("missing FlatBuffers contract version")?;
    let schema = relative_path(
        &values
            .remove("schema")
            .ok_or("missing FlatBuffers contract schema")?,
        "schema",
    )?;
    let include_dirs = values
        .remove("include_dirs")
        .ok_or("missing FlatBuffers contract include_dirs")?
        .split_whitespace()
        .map(|value| relative_path(value, "include_dirs"))
        .collect::<Result<Vec<_>, _>>()?;
    let rust_flags = values
        .remove("rust_flags")
        .ok_or("missing FlatBuffers contract rust_flags")?
        .split_whitespace()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if version.is_empty() {
        return Err("FlatBuffers compiler version is empty".into());
    }
    if include_dirs.is_empty() {
        return Err("FlatBuffers include directories are empty".into());
    }
    if rust_flags.is_empty() {
        return Err("FlatBuffers Rust flags are empty".into());
    }
    Ok(Contract {
        version,
        schema,
        include_dirs,
        rust_flags,
    })
}

fn resolve_compiler(version: &str) -> Result<PathBuf, String> {
    let compiler = env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| env::split_paths(&paths).collect::<Vec<_>>())
        .map(|directory| directory.join("flatc"))
        .find(|candidate| candidate.is_file())
        .ok_or("flatc must be available on PATH")?;
    let compiler = fs::canonicalize(&compiler)
        .map_err(|error| format!("resolve flatc executable {}: {error}", compiler.display()))?;
    if !compiler.is_file() {
        return Err(format!("flatc is not a file: {}", compiler.display()));
    }
    let output = Command::new(&compiler)
        .arg("--version")
        .output()
        .map_err(|error| format!("run flatc --version: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "flatc --version failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let actual = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let expected = format!("flatc version {version}");
    if actual != expected {
        return Err("flatc version mismatch".into());
    }
    Ok(compiler)
}

fn collect_schema_files(directory: &Path, files: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(directory).map_err(|error| {
        format!(
            "read FlatBuffers include directory {}: {error}",
            directory.display()
        )
    })?;
    for entry in entries {
        let path = entry
            .map_err(|error| format!("read FlatBuffers include entry: {error}"))?
            .path();
        if path.is_dir() {
            collect_schema_files(&path, files)?;
        } else if path.extension().is_some_and(|extension| extension == "fbs") {
            files.push(path);
        }
    }
    Ok(())
}

fn clear_rust_outputs(directory: &Path) -> Result<(), String> {
    fs::create_dir_all(directory).map_err(|error| {
        format!(
            "create Rust FlatBuffers output directory {}: {error}",
            directory.display()
        )
    })?;
    let entries = fs::read_dir(directory).map_err(|error| {
        format!(
            "read Rust FlatBuffers output directory {}: {error}",
            directory.display()
        )
    })?;
    for entry in entries {
        let path = entry
            .map_err(|error| format!("read Rust FlatBuffers output entry: {error}"))?
            .path();
        if path.is_dir() && !path.is_symlink() {
            clear_rust_outputs(&path)?;
            let mut inner = fs::read_dir(&path).map_err(|error| {
                format!(
                    "inspect Rust FlatBuffers output directory {}: {error}",
                    path.display()
                )
            })?;
            if inner.next().is_none() {
                fs::remove_dir(&path).map_err(|error| {
                    format!(
                        "remove empty Rust FlatBuffers output directory {}: {error}",
                        path.display()
                    )
                })?;
            }
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            fs::remove_file(&path).map_err(|error| {
                format!(
                    "remove stale Rust FlatBuffers output {}: {error}",
                    path.display()
                )
            })?;
        }
    }
    Ok(())
}

fn verify_runtime_pin(root: &Path, compiler_version: &str) -> Result<(), String> {
    let manifest_path = root.join("Cargo.toml");
    let manifest = fs::read_to_string(&manifest_path).map_err(|error| {
        format!(
            "read root Cargo manifest for flatbuffers pin {}: {error}",
            manifest_path.display()
        )
    })?;
    let line = manifest
        .lines()
        .find(|line| line.trim_start().starts_with("flatbuffers ="))
        .ok_or("root Cargo manifest must pin the flatbuffers runtime")?;
    let runtime_version = line
        .split('"')
        .nth(1)
        .ok_or("flatbuffers runtime pin must be quoted")?
        .trim_start_matches('=');
    if runtime_version != compiler_version {
        return Err("flatbuffers runtime and flatc versions must match".into());
    }
    Ok(())
}

pub fn generate_rust(root: &Path, output: &Path) -> Result<(), String> {
    let contract = read_contract(root)?;
    verify_runtime_pin(root, &contract.version)?;
    let compiler = resolve_compiler(&contract.version)?;
    let contract_path = root.join("tools/flatbuffers-codegen.conf");
    let support_path = root.join("build_support/flatbuffers_codegen.rs");
    println!("cargo:rerun-if-changed={}", contract_path.display());
    println!("cargo:rerun-if-changed={}", support_path.display());
    println!("cargo:rerun-if-changed={}", root.join("protocol").display());
    println!("cargo:rerun-if-changed={}", compiler.display());
    let mut schemas = Vec::new();
    for include_dir in &contract.include_dirs {
        let directory = root.join(include_dir);
        println!("cargo:rerun-if-changed={}", directory.display());
        collect_schema_files(&directory, &mut schemas)?;
    }
    schemas.sort();
    schemas.dedup();
    for schema in schemas {
        println!("cargo:rerun-if-changed={}", schema.display());
    }
    let schema = root.join(&contract.schema);
    if !schema.is_file() {
        return Err(format!(
            "FlatBuffers schema is missing: {}",
            schema.display()
        ));
    }
    clear_rust_outputs(output)?;
    let mut command = Command::new(&compiler);
    command.args(&contract.rust_flags);
    for include_dir in &contract.include_dirs {
        command.arg("-I").arg(root.join(include_dir));
    }
    let result = command
        .arg("-o")
        .arg(output)
        .arg(schema)
        .output()
        .map_err(|error| format!("run locked flatc for Rust bindings: {error}"))?;
    if !result.status.success() {
        return Err(format!(
            "flatc failed to generate Rust bindings: {}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        ));
    }
    Ok(())
}
