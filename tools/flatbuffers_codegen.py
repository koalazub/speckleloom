from __future__ import annotations

import argparse
import hashlib
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
from dataclasses import dataclass

ROOT = pathlib.Path(__file__).resolve().parents[1]
CONTRACT_FIELDS = {
    "version",
    "schema",
    "include_dirs",
    "python_output",
    "rust_flags",
    "python_flags",
}


class CodegenError(RuntimeError):
    pass


@dataclass(frozen=True)
class Contract:
    version: str
    schema: pathlib.Path
    include_dirs: tuple[pathlib.Path, ...]
    python_output: pathlib.Path
    rust_flags: tuple[str, ...]
    python_flags: tuple[str, ...]


@dataclass(frozen=True)
class CompilerIdentity:
    path: pathlib.Path
    version: str
    sha256: str


def relative_path(value: str, field: str) -> pathlib.Path:
    path = pathlib.Path(value)
    if (
        not value
        or path == pathlib.Path(".")
        or path.is_absolute()
        or ".." in path.parts
    ):
        raise CodegenError(
            f"FlatBuffers contract path {field} must stay in the repository"
        )
    return path


def read_contract(root: pathlib.Path) -> Contract:
    path = root / "tools" / "flatbuffers-codegen.conf"
    values: dict[str, str] = {}
    try:
        lines = path.read_text(encoding="utf-8").splitlines()
    except OSError as error:
        raise CodegenError(
            f"cannot read FlatBuffers contract {path}: {error}"
        ) from error
    for line in lines:
        if not line.strip():
            continue
        key, separator, value = line.partition("=")
        if not separator or key.strip() not in CONTRACT_FIELDS:
            raise CodegenError(f"invalid FlatBuffers contract line: {line!r}")
        key = key.strip()
        if key in values:
            raise CodegenError(f"duplicate FlatBuffers contract key {key}")
        values[key] = value.strip()
    missing = CONTRACT_FIELDS - values.keys()
    if missing or values.keys() != CONTRACT_FIELDS:
        raise CodegenError(
            "FlatBuffers contract keys differ from the required set; "
            f"missing={sorted(missing)}, unknown={sorted(values.keys() - CONTRACT_FIELDS)}"
        )
    include_dirs = tuple(
        relative_path(item, "include_dirs") for item in values["include_dirs"].split()
    )
    rust_flags = tuple(values["rust_flags"].split())
    python_flags = tuple(values["python_flags"].split())
    if not values["version"] or not include_dirs or not rust_flags or not python_flags:
        raise CodegenError("FlatBuffers contract has an empty required value")
    return Contract(
        version=values["version"],
        schema=relative_path(values["schema"], "schema"),
        include_dirs=include_dirs,
        python_output=relative_path(values["python_output"], "python_output"),
        rust_flags=rust_flags,
        python_flags=python_flags,
    )


def resolve_compiler(contract: Contract) -> CompilerIdentity:
    configured = os.environ.get("FLATC")
    if not configured:
        raise CodegenError(
            "FLATC must come from the locked Nix flake; PATH lookup is disabled"
        )
    candidate = pathlib.Path(configured)
    if not candidate.is_absolute():
        raise CodegenError(f"FLATC must be an absolute Nix store path: {configured}")
    try:
        compiler = candidate.resolve(strict=True)
    except OSError as error:
        raise CodegenError(f"cannot resolve FLATC {configured}: {error}") from error
    if not compiler.is_file() or compiler.name != "flatc":
        raise CodegenError(f"FLATC is not a flatc executable: {compiler}")
    store = pathlib.Path("/nix/store")
    if not compiler.is_relative_to(store):
        raise CodegenError(f"FLATC must resolve inside {store}: {compiler}")
    package = compiler.parent.parent
    if package.parent != store or not package.name.endswith(
        f"-flatbuffers-{contract.version}"
    ):
        raise CodegenError(
            f"FLATC package identity does not match flatbuffers {contract.version}: {compiler}"
        )
    result = subprocess.run(
        [str(compiler), "--version"],
        check=False,
        capture_output=True,
        text=True,
    )
    if result.returncode:
        raise CodegenError(
            f"flatc --version exited {result.returncode}: {result.stderr.strip()}"
        )
    version = result.stdout.strip()
    expected = f"flatc version {contract.version}"
    if version != expected:
        raise CodegenError(
            f"flatc version mismatch: expected {expected!r}, got {version!r}"
        )
    digest = hashlib.sha256(compiler.read_bytes()).hexdigest()
    return CompilerIdentity(compiler, version, digest)


def identity_text(identity: CompilerIdentity) -> str:
    return f"flatc={identity.path} version={identity.version} sha256={identity.sha256}"


def invoke_flatc(
    root: pathlib.Path,
    contract: Contract,
    identity: CompilerIdentity,
    output: pathlib.Path,
) -> None:
    if contract.python_flags.count("--gen-onefile") != 1:
        raise CodegenError(
            "Python flags must request --gen-onefile for same-schema accessor resolution"
        )
    schema = root / contract.schema
    if not schema.is_file():
        raise CodegenError(f"FlatBuffers schema is missing: {schema}")
    include_dirs = [root / path for path in contract.include_dirs]
    missing = [path for path in include_dirs if not path.is_dir()]
    if missing:
        raise CodegenError(f"FlatBuffers include directories are missing: {missing}")
    output.mkdir(parents=True, exist_ok=True)
    command = [str(identity.path), *contract.python_flags]
    for include_dir in include_dirs:
        command.extend(("-I", str(include_dir)))
    command.extend(("-o", str(output), str(schema)))
    result = subprocess.run(
        command,
        cwd=root,
        check=False,
        capture_output=True,
        text=True,
    )
    if result.returncode:
        raise CodegenError(
            "flatc Python generation failed "
            f"(exit {result.returncode}):\n{result.stdout}{result.stderr}"
        )
    if result.stdout:
        sys.stdout.write(result.stdout)
    if result.stderr:
        sys.stderr.write(result.stderr)
    write_python_compatibility_modules(root, contract, identity, output)


def write_python_compatibility_modules(
    root: pathlib.Path,
    contract: Contract,
    identity: CompilerIdentity,
    output: pathlib.Path,
) -> None:
    flags = list(contract.python_flags)
    flags.remove("--gen-onefile")
    command = [str(identity.path), *flags, "--file-names-only"]
    for include_dir in contract.include_dirs:
        command.extend(("-I", str(root / include_dir)))
    command.append(str(root / contract.schema))
    result = subprocess.run(
        command,
        cwd=root,
        check=False,
        capture_output=True,
        text=True,
    )
    if result.returncode:
        raise CodegenError(
            "flatc Python compatibility module listing failed "
            f"(exit {result.returncode}):\n{result.stdout}{result.stderr}"
        )
    module_paths = tuple(
        sorted(
            relative_path(line.strip(), "Python compatibility module")
            for line in result.stdout.splitlines()
            if line.strip()
        )
    )
    if not module_paths or any(path.suffix != ".py" for path in module_paths):
        raise CodegenError("flatc returned invalid Python compatibility module paths")
    if len(set(module_paths)) != len(module_paths):
        raise CodegenError("flatc returned duplicate Python compatibility module paths")
    implementations = tuple(path for path in output.glob("*.py") if path.is_file())
    if len(implementations) != 1 or not implementations[0].stem.isidentifier():
        raise CodegenError(
            "flatc one-file Python output must contain one importable root module"
        )
    implementation_name = implementations[0].stem
    for relative_path_value in module_paths:
        destination = output / relative_path_value
        destination.parent.mkdir(parents=True, exist_ok=True)
        if relative_path_value.name == "__init__.py":
            destination.touch(exist_ok=True)
            continue
        if destination.exists():
            raise CodegenError(
                f"flatc one-file output collides with compatibility module: {destination}"
            )
        destination.write_text(
            f"from {implementation_name} import *\n", encoding="utf-8"
        )


def file_tree(directory: pathlib.Path) -> dict[str, bytes]:
    if not directory.is_dir() or directory.is_symlink():
        return {}
    files: dict[str, bytes] = {}
    for path in sorted(directory.rglob("*")):
        if path.is_symlink():
            raise CodegenError(f"generated tree contains a symlink: {path}")
        if path.is_file():
            relative = path.relative_to(directory)
            if path.suffix == ".pyc" and "__pycache__" in relative.parts:
                continue
            files[relative.as_posix()] = path.read_bytes()
        elif not path.is_dir():
            raise CodegenError(f"generated tree contains a non-file entry: {path}")
    return files


def compare_trees(expected: pathlib.Path, actual: pathlib.Path) -> tuple[int, int]:
    expected_files = file_tree(expected)
    actual_files = file_tree(actual)
    expected_paths = expected_files.keys()
    actual_paths = actual_files.keys()
    missing = sorted(expected_paths - actual_paths)
    stale = sorted(actual_paths - expected_paths)
    changed = sorted(
        path
        for path in expected_paths & actual_paths
        if expected_files[path] != actual_files[path]
    )
    if missing or stale or changed:
        details = ["Python bindings drift detected"]
        for label, paths in (
            ("changed", changed),
            ("missing", missing),
            ("stale", stale),
        ):
            if paths:
                details.append(f"{label}: {', '.join(paths)}")
        raise CodegenError("\n".join(details))
    return len(expected_files), sum(len(content) for content in expected_files.values())


def scratch_parent() -> pathlib.Path:
    configured = os.environ.get("TMPDIR")
    if configured:
        parent = pathlib.Path(configured).resolve(strict=True)
        if not parent.is_dir():
            raise CodegenError(f"TMPDIR is not a directory: {parent}")
        return parent
    return pathlib.Path(tempfile.gettempdir()).resolve(strict=True)


def generated_directory(root: pathlib.Path, contract: Contract) -> pathlib.Path:
    destination = root / contract.python_output
    if not destination.resolve().is_relative_to(root.resolve()):
        raise CodegenError(f"Python output escapes the repository: {destination}")
    if destination.is_symlink():
        raise CodegenError(f"Python output must not be a symlink: {destination}")
    return destination


def generate(
    root: pathlib.Path, contract: Contract, identity: CompilerIdentity
) -> None:
    destination = generated_directory(root, contract)
    if destination.exists():
        if not destination.is_dir():
            raise CodegenError(f"Python output is not a directory: {destination}")
        shutil.rmtree(destination)
    invoke_flatc(root, contract, identity, destination)
    files = file_tree(destination)
    if not files:
        raise CodegenError(f"flatc generated no Python files in {destination}")
    print(
        f"generated {len(files)} Python files ({sum(map(len, files.values()))} bytes); "
        f"{identity_text(identity)}"
    )


def check(root: pathlib.Path, contract: Contract, identity: CompilerIdentity) -> None:
    reviewed = generated_directory(root, contract)
    with tempfile.TemporaryDirectory(
        prefix="flatbuffers-python-check-", dir=scratch_parent()
    ) as temporary:
        expected = pathlib.Path(temporary) / "generated"
        invoke_flatc(root, contract, identity, expected)
        count, size = compare_trees(expected, reviewed)
    print(
        f"Python bindings current: {count} files ({size} bytes); "
        f"{identity_text(identity)}"
    )


def reproducible(
    root: pathlib.Path, contract: Contract, identity: CompilerIdentity
) -> None:
    with tempfile.TemporaryDirectory(
        prefix="flatbuffers-python-first-", dir=scratch_parent()
    ) as first_dir:
        with tempfile.TemporaryDirectory(
            prefix="flatbuffers-python-second-", dir=scratch_parent()
        ) as second_dir:
            first = pathlib.Path(first_dir) / "generated"
            second = pathlib.Path(second_dir) / "generated"
            invoke_flatc(root, contract, identity, first)
            invoke_flatc(root, contract, identity, second)
            count, size = compare_trees(first, second)
    print(
        f"Python codegen reproducible: {count} files ({size} bytes); "
        f"{identity_text(identity)}"
    )


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser()
    parser.add_argument("command", choices=("generate", "check", "reproducible"))
    parser.add_argument("--root", type=pathlib.Path, default=ROOT)
    return parser


def main() -> int:
    arguments = build_parser().parse_args()
    try:
        root = arguments.root.resolve(strict=True)
        contract = read_contract(root)
        identity = resolve_compiler(contract)
        if arguments.command == "generate":
            generate(root, contract, identity)
        elif arguments.command == "check":
            check(root, contract, identity)
        else:
            reproducible(root, contract, identity)
    except CodegenError as error:
        print(f"flatbuffers-codegen: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
