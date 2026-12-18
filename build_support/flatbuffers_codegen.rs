use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContractKey {
    Version,
    Schema,
    IncludeDirs,
    RustFlags,
}

impl ContractKey {
    pub const ALL: [Self; 4] = [
        Self::Version,
        Self::Schema,
        Self::IncludeDirs,
        Self::RustFlags,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Version => "version",
            Self::Schema => "schema",
            Self::IncludeDirs => "include_dirs",
            Self::RustFlags => "rust_flags",
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        for key in Self::ALL {
            if key.name() == value {
                return Ok(key);
            }
        }
        Err(format!("unknown FlatBuffers contract key {value}"))
    }

    const fn index(self) -> usize {
        match self {
            Self::Version => 0,
            Self::Schema => 1,
            Self::IncludeDirs => 2,
            Self::RustFlags => 3,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodegenContract {
    pub version: String,
    pub schema: PathBuf,
    pub include_dirs: Vec<PathBuf>,
    pub rust_flags: Vec<String>,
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

fn key_slot_mut(
    values: &mut [Option<String>; 4],
    key: ContractKey,
) -> Result<&mut Option<String>, String> {
    values
        .get_mut(key.index())
        .ok_or_else(|| format!("FlatBuffers contract key {} is out of range", key.name()))
}

fn key_slot(values: &[Option<String>; 4], key: ContractKey) -> Result<&Option<String>, String> {
    values
        .get(key.index())
        .ok_or_else(|| format!("FlatBuffers contract key {} is out of range", key.name()))
}

fn take_key(values: &mut [Option<String>; 4], key: ContractKey) -> Result<String, String> {
    let missing = || format!("missing FlatBuffers contract key {}", key.name());
    values
        .get_mut(key.index())
        .ok_or_else(missing)?
        .take()
        .ok_or_else(missing)
}

pub fn parse_contract(contents: &str) -> Result<CodegenContract, String> {
    let mut values: [Option<String>; 4] = std::array::from_fn(|_| None);
    for line in contents.lines().filter(|line| !line.trim().is_empty()) {
        let (key, value) = line
            .split_once('=')
            .ok_or("FlatBuffers contract lines must be key=value")?;
        let key = ContractKey::parse(key.trim())?;
        let slot = key_slot_mut(&mut values, key)?;
        if slot.is_some() {
            return Err(format!("duplicate FlatBuffers contract key {}", key.name()));
        }
        *slot = Some(value.trim().to_owned());
    }
    for key in ContractKey::ALL {
        if key_slot(&values, key)?.is_none() {
            return Err(format!("missing FlatBuffers contract key {}", key.name()));
        }
    }
    let version = take_key(&mut values, ContractKey::Version)?;
    let schema = relative_path(&take_key(&mut values, ContractKey::Schema)?, "schema")?;
    let include_dirs = take_key(&mut values, ContractKey::IncludeDirs)?
        .split_whitespace()
        .map(|value| relative_path(value, "include_dirs"))
        .collect::<Result<Vec<_>, _>>()?;
    let rust_flags = take_key(&mut values, ContractKey::RustFlags)?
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
    Ok(CodegenContract {
        version,
        schema,
        include_dirs,
        rust_flags,
    })
}

fn read_contract(root: &Path) -> Result<CodegenContract, String> {
    let path = root.join("tools/flatbuffers-codegen.conf");
    let contents = fs::read_to_string(&path).map_err(|error| {
        format!(
            "read FlatBuffers codegen contract {}: {error}",
            path.display()
        )
    })?;
    parse_contract(&contents)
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

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = "version=25.12.19\nschema=protocol/capture.fbs\ninclude_dirs=protocol\nrust_flags=--rust --filename-suffix _generated --gen-all\n";

    #[test]
    fn codegen_contract_parses_typed_fields_and_preserves_order() {
        let contract = parse_contract(VALID).unwrap();
        assert_eq!(contract.version, "25.12.19");
        assert_eq!(contract.schema, PathBuf::from("protocol/capture.fbs"));
        assert_eq!(contract.include_dirs, vec![PathBuf::from("protocol")]);
        assert_eq!(
            contract.rust_flags,
            vec!["--rust", "--filename-suffix", "_generated", "--gen-all"]
        );
        for key in ContractKey::ALL {
            assert_eq!(ContractKey::parse(key.name()), Ok(key));
        }
    }

    #[test]
    fn codegen_contract_rejects_duplicate_unknown_and_missing_keys() {
        let duplicate = format!("{VALID}version=25.12.19\n");
        assert_eq!(
            parse_contract(&duplicate),
            Err("duplicate FlatBuffers contract key version".into())
        );
        let unknown = VALID.replace(
            "include_dirs=protocol",
            "include_dirs=protocol\nmystery=value",
        );
        assert_eq!(
            parse_contract(&unknown),
            Err("unknown FlatBuffers contract key mystery".into())
        );
        let missing = VALID.replace(
            "rust_flags=--rust --filename-suffix _generated --gen-all\n",
            "",
        );
        assert_eq!(
            parse_contract(&missing),
            Err("missing FlatBuffers contract key rust_flags".into())
        );
        assert_eq!(
            parse_contract("not-a-pair"),
            Err("FlatBuffers contract lines must be key=value".into())
        );
    }

    #[test]
    fn codegen_contract_rejects_unsafe_paths_and_empty_values() {
        for invalid in ["../outside.fbs", "/absolute.fbs", "."] {
            let contents =
                VALID.replace("schema=protocol/capture.fbs", &format!("schema={invalid}"));
            assert_eq!(
                parse_contract(&contents),
                Err("FlatBuffers contract path schema must stay inside the repository".into())
            );
        }
        let empty_version = VALID.replace("version=25.12.19", "version=");
        assert_eq!(
            parse_contract(&empty_version),
            Err("FlatBuffers compiler version is empty".into())
        );
        let empty_include = VALID.replace("include_dirs=protocol", "include_dirs=");
        assert_eq!(
            parse_contract(&empty_include),
            Err("FlatBuffers include directories are empty".into())
        );
        let empty_flags = VALID.replace(
            "rust_flags=--rust --filename-suffix _generated --gen-all",
            "rust_flags=",
        );
        assert_eq!(
            parse_contract(&empty_flags),
            Err("FlatBuffers Rust flags are empty".into())
        );
    }

    #[test]
    fn codegen_contract_reports_every_missing_and_duplicate_required_key() {
        for key in ContractKey::ALL {
            let prefix = format!("{}=", key.name());
            let line = VALID
                .lines()
                .find(|line| line.starts_with(&prefix))
                .expect("fixture contains every required key");
            let missing = VALID.replace(&format!("{line}\n"), "");
            assert_eq!(
                parse_contract(&missing),
                Err(format!("missing FlatBuffers contract key {}", key.name()))
            );
            let duplicate = format!("{VALID}{line}\n");
            assert_eq!(
                parse_contract(&duplicate),
                Err(format!("duplicate FlatBuffers contract key {}", key.name()))
            );
        }
    }

    #[test]
    fn codegen_contract_rejects_traversal_in_every_path_field_and_edge_syntax() {
        for invalid in [
            "../outside.fbs",
            "/absolute.fbs",
            ".",
            "protocol/../outside.fbs",
            "..",
        ] {
            let schema = VALID.replace("schema=protocol/capture.fbs", &format!("schema={invalid}"));
            assert_eq!(
                parse_contract(&schema),
                Err("FlatBuffers contract path schema must stay inside the repository".into())
            );
            for include in [invalid, &format!("protocol {invalid}")] {
                let include_dirs =
                    VALID.replace("include_dirs=protocol", &format!("include_dirs={include}"));
                assert_eq!(
                    parse_contract(&include_dirs),
                    Err(
                        "FlatBuffers contract path include_dirs must stay inside the repository"
                            .into()
                    )
                );
            }
        }
        let empty_schema = VALID.replace("schema=protocol/capture.fbs", "schema=");
        assert_eq!(
            parse_contract(&empty_schema),
            Err("FlatBuffers contract path schema must stay inside the repository".into())
        );
        let empty_include = VALID.replace("include_dirs=protocol", "include_dirs=");
        assert_eq!(
            parse_contract(&empty_include),
            Err("FlatBuffers include directories are empty".into())
        );
        assert_eq!(
            parse_contract(
                "version=25.12.19\nschema protocol/capture.fbs\ninclude_dirs=protocol\nrust_flags=--rust\n"
            ),
            Err("FlatBuffers contract lines must be key=value".into())
        );
        assert_eq!(
            ContractKey::parse("mystery"),
            Err("unknown FlatBuffers contract key mystery".into())
        );
        let whitespace = "\n version = 25.12.19 \r\n schema = protocol/capture.fbs \n include_dirs = protocol\tprotocol2 \n rust_flags = --rust --gen-all \n\n";
        let contract = parse_contract(whitespace).unwrap();
        assert_eq!(contract.version, "25.12.19");
        assert_eq!(contract.schema, PathBuf::from("protocol/capture.fbs"));
        assert_eq!(
            contract.include_dirs,
            vec![PathBuf::from("protocol"), PathBuf::from("protocol2")]
        );
        assert_eq!(contract.rust_flags, vec!["--rust", "--gen-all"]);
        let whitespace_include = VALID.replace("include_dirs=protocol", "include_dirs=   ");
        assert_eq!(
            parse_contract(&whitespace_include),
            Err("FlatBuffers include directories are empty".into())
        );
        let whitespace_flags = VALID.replace(
            "rust_flags=--rust --filename-suffix _generated --gen-all",
            "rust_flags=   ",
        );
        assert_eq!(
            parse_contract(&whitespace_flags),
            Err("FlatBuffers Rust flags are empty".into())
        );
    }
}
