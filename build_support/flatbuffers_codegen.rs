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

fn relative_path(value: &str, field: &str) -> PathBuf {
    let path = PathBuf::from(value);
    assert!(
        !value.is_empty()
            && !path.is_absolute()
            && path != Path::new(".")
            && !path.components().any(|part| part == Component::ParentDir),
        "FlatBuffers contract path {field} must stay inside the repository"
    );
    path
}

fn read_contract(root: &Path) -> Contract {
    let path = root.join("tools/flatbuffers-codegen.conf");
    let contents = fs::read_to_string(&path).expect("read FlatBuffers codegen contract");
    let mut values = BTreeMap::new();
    for line in contents.lines().filter(|line| !line.trim().is_empty()) {
        let (key, value) = line
            .split_once('=')
            .expect("FlatBuffers contract lines must be key=value");
        assert!(
            values
                .insert(key.trim().to_owned(), value.trim().to_owned())
                .is_none(),
            "duplicate FlatBuffers contract key {key}"
        );
    }
    let expected = [
        "version",
        "schema",
        "include_dirs",
        "python_output",
        "rust_flags",
        "python_flags",
    ];
    assert_eq!(
        values.len(),
        expected.len(),
        "FlatBuffers codegen contract has missing or unknown keys"
    );
    for key in expected {
        assert!(
            values.contains_key(key),
            "missing FlatBuffers contract key {key}"
        );
    }
    let version = values.remove("version").expect("validated version");
    let schema = relative_path(
        &values.remove("schema").expect("validated schema"),
        "schema",
    );
    let include_dirs = values
        .remove("include_dirs")
        .expect("validated include directories")
        .split_whitespace()
        .map(|value| relative_path(value, "include_dirs"))
        .collect::<Vec<_>>();
    let _python_output = relative_path(
        &values
            .remove("python_output")
            .expect("validated Python output"),
        "python_output",
    );
    let rust_flags = values
        .remove("rust_flags")
        .expect("validated Rust flags")
        .split_whitespace()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let python_flags = values
        .remove("python_flags")
        .expect("validated Python flags")
        .split_whitespace()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert!(!version.is_empty(), "FlatBuffers compiler version is empty");
    assert!(
        !include_dirs.is_empty(),
        "FlatBuffers include directories are empty"
    );
    assert!(!rust_flags.is_empty(), "FlatBuffers Rust flags are empty");
    assert!(
        !python_flags.is_empty(),
        "FlatBuffers Python flags are empty"
    );
    Contract {
        version,
        schema,
        include_dirs,
        rust_flags,
    }
}

fn resolve_compiler(version: &str) -> (PathBuf, String) {
    let configured = env::var_os("FLATC").expect("FLATC must come from the locked Nix flake");
    let configured = PathBuf::from(configured);
    assert!(
        configured.is_absolute(),
        "FLATC must be an absolute Nix store path"
    );
    let compiler = fs::canonicalize(&configured).expect("resolve locked FLATC executable");
    assert!(
        compiler.is_file(),
        "FLATC is not a file: {}",
        compiler.display()
    );
    assert_eq!(
        compiler.file_name().and_then(|name| name.to_str()),
        Some("flatc")
    );
    let store = Path::new("/nix/store");
    assert!(
        compiler.starts_with(store),
        "FLATC must resolve inside /nix/store"
    );
    let package = compiler
        .parent()
        .and_then(Path::parent)
        .expect("resolve FlatBuffers Nix package path");
    assert_eq!(package.parent(), Some(store));
    assert!(
        package
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(&format!("-flatbuffers-{version}"))),
        "FLATC package identity does not match flatbuffers {version}: {}",
        compiler.display()
    );
    let output = Command::new(&compiler)
        .arg("--version")
        .output()
        .expect("run locked flatc --version");
    assert!(
        output.status.success(),
        "flatc --version failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let actual = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let expected = format!("flatc version {version}");
    assert_eq!(actual, expected, "locked flatc version mismatch");
    println!(
        "cargo:warning=FlatBuffers compiler identity: {} ({actual})",
        compiler.display()
    );
    (compiler, actual)
}

fn collect_schema_files(directory: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory).expect("read FlatBuffers include directory") {
        let path = entry.expect("read FlatBuffers include entry").path();
        if path.is_dir() {
            collect_schema_files(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "fbs") {
            files.push(path);
        }
    }
}

fn clear_rust_outputs(directory: &Path) {
    fs::create_dir_all(directory).expect("create Rust FlatBuffers output directory");
    for entry in fs::read_dir(directory).expect("read Rust FlatBuffers output directory") {
        let path = entry.expect("read Rust FlatBuffers output entry").path();
        if path.is_dir() && !path.is_symlink() {
            clear_rust_outputs(&path);
            if fs::read_dir(&path)
                .expect("inspect Rust FlatBuffers output directory")
                .next()
                .is_none()
            {
                fs::remove_dir(path).expect("remove empty Rust FlatBuffers output directory");
            }
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            fs::remove_file(path).expect("remove stale Rust FlatBuffers output");
        }
    }
}

pub fn generate_rust(root: &Path, output: &Path) {
    let contract = read_contract(root);
    let (compiler, _) = resolve_compiler(&contract.version);
    let contract_path = root.join("tools/flatbuffers-codegen.conf");
    let support_path = root.join("build_support/flatbuffers_codegen.rs");
    println!("cargo:rerun-if-env-changed=FLATC");
    println!("cargo:rerun-if-changed={}", contract_path.display());
    println!("cargo:rerun-if-changed={}", support_path.display());
    println!("cargo:rerun-if-changed={}", root.join("protocol").display());
    println!("cargo:rerun-if-changed={}", compiler.display());
    let mut schemas = Vec::new();
    for include_dir in &contract.include_dirs {
        let directory = root.join(include_dir);
        println!("cargo:rerun-if-changed={}", directory.display());
        collect_schema_files(&directory, &mut schemas);
    }
    schemas.sort();
    schemas.dedup();
    for schema in schemas {
        println!("cargo:rerun-if-changed={}", schema.display());
    }
    let schema = root.join(&contract.schema);
    assert!(
        schema.is_file(),
        "FlatBuffers schema is missing: {}",
        schema.display()
    );
    clear_rust_outputs(output);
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
        .expect("run locked flatc for Rust bindings");
    assert!(
        result.status.success(),
        "flatc failed to generate Rust bindings: {}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}
