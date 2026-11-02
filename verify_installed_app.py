#!/usr/bin/env python3
"""Verify the installed development app without opening a camera or recording.

Checks exact LaunchServices resolution, Spotlight discovery, bundle metadata,
and signatures before/after launch by name. Leaves the launched app open and
never quits or modifies an existing app instance.
"""

from __future__ import annotations

import json
import plistlib
import subprocess
from pathlib import Path

APP = Path("/Applications/Prophesee Capture.app")
IDENTIFIER = "me.cokoala.prophesee-capture"
EXECUTABLE = APP / "Contents" / "MacOS" / "prophesee-gpui"


def run(*args: str) -> dict[str, object]:
    result = subprocess.run(args, capture_output=True, text=True, timeout=15)
    entry = {
        "exit_code": result.returncode,
        "stdout": result.stdout.strip(),
        "stderr": result.stderr.strip(),
    }
    if result.returncode:
        raise RuntimeError(f"{args[0]}: {json.dumps(entry)}")
    return entry


def verify() -> dict[str, object]:
    manifest_path = APP / "Contents" / "Resources" / "build.json"
    if manifest_path.is_symlink() or not manifest_path.is_file():
        raise RuntimeError(
            f"Required Nix runtime manifest is missing or not a regular file: {manifest_path}"
        )
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    if (
        not isinstance(manifest, dict)
        or manifest.get("format") != "nix-managed-application-v1"
        or manifest.get("bundleIdentifier") != IDENTIFIER
    ):
        raise RuntimeError(
            f"Installed bundle has an unsupported Nix manifest: {manifest_path}"
        )
    runtime_value = manifest.get("pythonRuntime")
    if not isinstance(runtime_value, str):
        raise RuntimeError(f"Runtime manifest has no Python closure: {manifest_path}")
    runtime = Path(runtime_value)
    if not runtime.is_absolute() or runtime.parent != Path("/nix/store"):
        raise RuntimeError(f"Invalid declared Python runtime: {runtime_value}")
    info = plistlib.loads((APP / "Contents" / "Info.plist").read_bytes())
    if (
        info.get("CFBundleIdentifier") != IDENTIFIER
        or info.get("CFBundlePackageType") != "APPL"
        or info.get("CFBundleExecutable") != EXECUTABLE.name
    ):
        raise RuntimeError("Installed bundle metadata does not match the app")
    run("/usr/bin/codesign", "--verify", "--deep", "--strict", str(APP))
    signature = run("/usr/bin/codesign", "--display", "--verbose=2", str(APP))
    script = """ObjC.import('AppKit');
const url = $.NSWorkspace.sharedWorkspace.URLForApplicationWithBundleIdentifier('me.cokoala.prophesee-capture');
if (!url) throw new Error('Bundle ID did not resolve');
ObjC.unwrap(url.path);"""
    lookup = run("/usr/bin/osascript", "-l", "JavaScript", "-e", script)
    if lookup["stdout"] != str(APP):
        raise RuntimeError(f"Bundle identifier resolves to another copy: {lookup}")
    spotlight = run("/usr/bin/mdfind", f'kMDItemCFBundleIdentifier == "{IDENTIFIER}"')
    if str(APP) not in str(spotlight["stdout"]).splitlines():
        raise RuntimeError(
            "Installed app is not yet in Spotlight. Retry after indexing."
        )
    metadata = run(
        "/usr/bin/mdls",
        "-name",
        "kMDItemDisplayName",
        "-name",
        "kMDItemContentType",
        "-name",
        "kMDItemCFBundleIdentifier",
        str(APP),
    )
    launch = run("/usr/bin/open", "-g", "-a", "Prophesee Capture")
    # Query LaunchServices-owned processes instead of accepting an arbitrary
    # source/test binary with the same executable name as evidence of launch.
    running_script = """ObjC.import('AppKit');
const apps = $.NSRunningApplication.runningApplicationsWithBundleIdentifier('me.cokoala.prophesee-capture');
const paths = [];
for (let i = 0; i < apps.count; i++) {
    const app = apps.objectAtIndex(i);
    paths.push({pid: Number(app.processIdentifier), executable: ObjC.unwrap(app.executableURL.path)});
}
JSON.stringify(paths);"""
    applications = json.loads(
        str(
            run("/usr/bin/osascript", "-l", "JavaScript", "-e", running_script)[
                "stdout"
            ]
        )
    )
    processes = [app for app in applications if app["executable"] == str(EXECUTABLE)]
    if not processes:
        raise RuntimeError(
            "Launch returned success but the installed app is not running"
        )
    verification = run("/usr/bin/codesign", "--verify", "--deep", "--strict", str(APP))
    return {
        "launchservices_resolves_to": lookup["stdout"],
        "launch_by_name": launch,
        "installed_app_processes": processes,
        "spotlight_contains_installed_app": True,
        "metadata": metadata,
        "signature": signature,
        "signature_after_launch": verification,
        "raycast_search_ui_tested": False,
    }


if __name__ == "__main__":
    print(json.dumps(verify(), indent=2))
