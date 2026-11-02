"""Verify the running GPUI window follows macOS appearance, restoring the original setting.

Temporarily toggles only macOS dark mode, captures one exact window, and uses
native Vision OCR plus pixel colors. Does not restart the app or access hardware.
"""

import pathlib
import subprocess
import sys
import tempfile

from ui_test_native import NativeUIHelper, install_native_helper, native_helper

ROOT = pathlib.Path(__file__).resolve().parent
SCRATCH = pathlib.Path.home() / ".hermes/cache/scratch"


def assert_gui_unlocked():
    helper = native_helper()
    if helper is None:
        raise RuntimeError(
            "The persistent native UI helper must be started before GUI acceptance"
        )
    helper.preflight()


def windows(pid=None):
    helper = native_helper()
    if helper is None:
        raise RuntimeError(
            "The persistent native UI helper must be started before window observation"
        )
    return helper.windows(pid)


def await_window(pid, title=None, excluding=(), timeout=8):
    helper = native_helper()
    if helper is None:
        raise RuntimeError(
            "The persistent native UI helper must be started before window observation"
        )
    return helper.await_window(pid, title, excluding, timeout)


def run(*args):
    result = subprocess.run(args, capture_output=True, text=True, timeout=30)
    if result.returncode:
        raise RuntimeError(
            f"Helper failed with exit {result.returncode}: {args!r}\n{result.stdout.strip()}\n{result.stderr.strip()}"
        )
    return result.stdout.strip()


def dark_mode(value=None):
    command = (
        "get dark mode"
        if value is None
        else f"set dark mode to {'true' if value else 'false'}"
    )
    result = run(
        "/usr/bin/osascript",
        "-e",
        f'tell application "System Events" to tell appearance preferences to {command}',
    )
    if value is None:
        if result not in ("true", "false"):
            raise RuntimeError(f"Unexpected appearance state: {result}")
        return result == "true"


def capture(window_id, label, recognize_text=True):
    helper = native_helper()
    if helper is None:
        raise RuntimeError("The persistent native UI helper is unavailable")
    path = helper.evidence_root / f"{label}.png"
    capture_result = helper.request("capture", window_id=int(window_id), path=str(path))
    result = helper.request("inspect", path=str(path), recognize_text=recognize_text)
    result["window"] = capture_result
    result["window_id"] = int(window_id)
    result["window_bounds"] = capture_result["window_bounds"]
    result["image_path"] = str(path)
    return path, result


def assert_palette_colors(evidence, background, surface):
    observed = [item["hex"] for item in evidence["colors"]]
    assert observed, "Screenshot contains no measured palette colors"

    def distance(expected, actual):
        expected = int(expected, 16)
        actual = int(actual, 16)
        return max(
            abs(((expected >> shift) & 255) - ((actual >> shift) & 255))
            for shift in (16, 8, 0)
        )

    matches = {}
    for expected in (background, surface):
        actual = min(observed, key=lambda value: distance(expected, value))
        error = distance(expected, actual)
        assert error <= 1, (
            f"Wrong GPUI palette: expected #{expected}, closest measured #{actual}, "
            f"maximum channel difference {error}; allowed ICC round-trip quantization is 1"
        )
        matches[expected] = actual
    return matches


def main():
    SCRATCH.mkdir(parents=True, exist_ok=True)
    root = pathlib.Path(tempfile.mkdtemp(prefix="prophesee-appearance-", dir=SCRATCH))
    home = root / "home"
    home.mkdir()
    helper = NativeUIHelper(root, home)
    helper.start()
    install_native_helper(helper)
    try:
        helper.preflight()
        window_id = int(sys.argv[1])
        original = dark_mode()
        try:
            for value, label, background, surface in (
                (False, "live-light", "f1f3f6", "ffffff"),
                (True, "live-dark", "15171b", "202329"),
            ):
                dark_mode(value)
                assert dark_mode() == value, "macOS appearance did not change"
                path, result = capture(window_id, label)
                assert_palette_colors(result, background, surface)
                strings = [item["text"] for item in result["text"]]
                for text in (
                    "Prophesee Capture",
                    "Camera",
                    "Synthetic demo",
                    "Event preview",
                ):
                    assert any(
                        text.lower() in candidate.lower() for candidate in strings
                    ), f"Missing visible text: {text}"
                print(
                    f"PASS {label}: macOS appearance and GPUI colors agree. {len(strings)} OCR text regions. Same window {window_id}."
                )
                print(f"Screenshot: {path}")
        finally:
            dark_mode(original)
            assert dark_mode() == original, "Original macOS appearance was not restored"
            print(f"Restored original macOS dark mode: {original}")
    finally:
        helper.close()
        install_native_helper(None)


if __name__ == "__main__":
    main()
