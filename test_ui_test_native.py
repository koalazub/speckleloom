from __future__ import annotations

import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import threading
import unittest

from PIL import Image, ImageDraw, ImageFont

from ui_test_native import NativeUIHelper, start_owned_child, terminate_owned_child
from verify_gpui_runtime import Session


class OwnedChildNotificationTests(unittest.TestCase):
    def test_new_action_child_is_selected_and_terminated_without_touching_existing_child(
        self,
    ):
        with tempfile.TemporaryDirectory(prefix="owned-picker-child-") as temporary:
            children = []

            def launch():
                child = subprocess.Popen(
                    [
                        sys.executable,
                        "-I",
                        "-B",
                        "-c",
                        "import sys; sys.stdin.buffer.read()",
                        temporary,
                    ],
                    stdin=subprocess.PIPE,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )
                children.append(child)
                return child

            existing = launch()
            try:
                owned, started = start_owned_child(os.getpid(), temporary, launch)
                self.assertEqual(owned.pid, started.pid)
                self.assertNotEqual(owned.pid, existing.pid)
                self.assertEqual(owned.ppid(), os.getpid())
                terminate_owned_child(owned)
                self.assertLess(started.wait(timeout=3), 0)
                self.assertIsNone(existing.poll())
                terminate_owned_child(owned)
            finally:
                for child in children:
                    if child.stdin is not None:
                        child.stdin.close()
                    child.wait(timeout=3)

    def test_delayed_fork_wakes_the_registered_parent_observer(self):
        with tempfile.TemporaryDirectory(
            prefix="owned-picker-notification-"
        ) as temporary:
            release = threading.Event()
            children = []

            def launch_after_release():
                if release.wait(timeout=3):
                    children.append(
                        subprocess.Popen(
                            [
                                sys.executable,
                                "-I",
                                "-B",
                                "-c",
                                "import sys; sys.stdin.buffer.read()",
                                temporary,
                            ],
                            stdin=subprocess.PIPE,
                            stdout=subprocess.DEVNULL,
                            stderr=subprocess.DEVNULL,
                        )
                    )

            launcher = threading.Thread(target=launch_after_release)
            launcher.start()
            try:
                owned, _ = start_owned_child(os.getpid(), temporary, release.set)
                launcher.join(timeout=3)
                self.assertFalse(launcher.is_alive())
                self.assertEqual(len(children), 1)
                self.assertEqual(owned.pid, children[0].pid)
                terminate_owned_child(owned)
                self.assertLess(children[0].wait(timeout=3), 0)
            finally:
                release.set()
                launcher.join(timeout=3)
                for child in children:
                    if child.stdin is not None:
                        child.stdin.close()
                    child.wait(timeout=3)


class SessionNotificationTests(unittest.TestCase):
    def test_process_exit_without_an_evidence_write_wakes_waiter(self):
        with tempfile.TemporaryDirectory(prefix="gpui-session-exit-") as temporary:
            root = pathlib.Path(temporary)
            channel = root / "channel"
            home = root / "home"
            channel.mkdir()
            home.mkdir()
            log = (root / "app.log").open("wb")
            child = subprocess.Popen(
                [
                    sys.executable,
                    "-I",
                    "-B",
                    "-c",
                    "import sys; print('ready', flush=True); sys.stdin.readline()",
                ],
                cwd=root,
                env={"HOME": str(home), "PATH": "/usr/bin:/bin"},
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=log,
            )
            child_stdin = child.stdin
            child_stdout = child.stdout
            assert child_stdin is not None and child_stdout is not None
            session = Session.__new__(Session)
            session.root = root
            session.home = home
            session.channel = channel
            session.child = child
            session.log = log
            registered = threading.Event()
            ready = []

            def release_child():
                ready.append(child_stdout.readline())
                if registered.wait(timeout=5):
                    child_stdin.write(b"exit\n")
                    child_stdin.flush()

            releaser = threading.Thread(target=release_child)
            releaser.start()
            checks = 0

            def never_matches(_state):
                nonlocal checks
                checks += 1
                if checks == 1:
                    registered.set()
                return False

            try:
                with self.assertRaisesRegex(AssertionError, "App exited 0"):
                    session.await_state(never_matches, timeout=5)
                self.assertGreaterEqual(checks, 2)
                releaser.join(timeout=2)
                self.assertEqual(ready, [b"ready\n"])
                self.assertFalse(releaser.is_alive())
                self.assertFalse((channel / "evidence.txt").exists())
                self.assertFalse((channel / "request.tsv").exists())
                self.assertEqual(child.wait(timeout=2), 0)
            finally:
                releaser.join(timeout=2)
                if child.poll() is None:
                    child_stdin.close()
                    child.terminate()
                    child.wait(timeout=2)
                releaser.join(timeout=2)
                child_stdin.close()
                child_stdout.close()
                log.close()


class NativeUIHelperCompilerTests(unittest.TestCase):
    def test_discovered_swift_driver_compiles_and_runs_program(self):
        with tempfile.TemporaryDirectory(prefix="native-swift-driver-") as temporary:
            root = pathlib.Path(temporary)
            evidence_root = root / "evidence"
            home = root / "home"
            evidence_root.mkdir()
            home.mkdir()
            helper = NativeUIHelper(evidence_root, home)
            try:
                toolchain = helper.timings["toolchain"]
                compiler_invocation = toolchain["compiler_invocation"]
                self.assertNotEqual(
                    pathlib.Path(compiler_invocation).name, "swift-frontend"
                )
                inherited_environment = dict(os.environ)
                nix_sdk_only = NativeUIHelper._is_nix_sdk_developer_directory(
                    inherited_environment
                )
                inherited_sdk = subprocess.run(
                    ["/usr/bin/xcrun", "--sdk", "macosx", "--show-sdk-path"],
                    env=inherited_environment,
                    capture_output=True,
                    text=True,
                    timeout=30,
                    check=False,
                )
                if nix_sdk_only:
                    self.assertFalse(
                        pathlib.Path(toolchain["sdk"]).is_relative_to("/nix/store"),
                        toolchain,
                    )
                    system_environment = dict(inherited_environment)
                    system_environment.pop("DEVELOPER_DIR", None)
                    selected_developer_directory = subprocess.run(
                        ["/usr/bin/xcode-select", "-p"],
                        env=system_environment,
                        capture_output=True,
                        text=True,
                        timeout=30,
                        check=False,
                    )
                    self.assertEqual(
                        selected_developer_directory.returncode,
                        0,
                        selected_developer_directory.stdout
                        + selected_developer_directory.stderr,
                    )
                    self.assertEqual(
                        toolchain["developer_directory_source"],
                        "system_selection_after_nix_sdk",
                    )
                    self.assertEqual(
                        toolchain["developer_dir"],
                        selected_developer_directory.stdout.strip(),
                    )
                    self.assertTrue(
                        pathlib.Path(compiler_invocation).is_relative_to(
                            pathlib.Path(selected_developer_directory.stdout.strip())
                        )
                    )
                else:
                    self.assertEqual(
                        inherited_sdk.returncode,
                        0,
                        inherited_sdk.stdout + inherited_sdk.stderr,
                    )
                selected_sdk_environment = dict(os.environ)
                selected_sdk_environment["DEVELOPER_DIR"] = toolchain["developer_dir"]
                selected_sdk = subprocess.run(
                    ["/usr/bin/xcrun", "--sdk", "macosx", "--show-sdk-path"],
                    env=selected_sdk_environment,
                    capture_output=True,
                    text=True,
                    timeout=30,
                    check=False,
                )
                self.assertEqual(
                    selected_sdk.returncode,
                    0,
                    selected_sdk.stdout + selected_sdk.stderr,
                )
                self.assertEqual(
                    pathlib.Path(toolchain["sdk"]).resolve(strict=True),
                    pathlib.Path(selected_sdk.stdout.strip()).resolve(strict=True),
                )
                source = root / "driver-regression.swift"
                binary = root / "driver-regression"
                source.write_text(
                    "@main\n"
                    "struct DriverRegression {\n"
                    "    static func main() {\n"
                    '        print("swift-driver-regression")\n'
                    "    }\n"
                    "}\n"
                )
                environment = dict(os.environ)
                environment["DEVELOPER_DIR"] = toolchain["developer_dir"]
                environment["SDKROOT"] = toolchain["sdk"]
                compilation = subprocess.run(
                    [
                        compiler_invocation,
                        "-parse-as-library",
                        "-O",
                        "-swift-version",
                        "6",
                        "-strict-concurrency=complete",
                        "-sdk",
                        toolchain["sdk"],
                        str(source),
                        "-o",
                        str(binary),
                    ],
                    env=environment,
                    capture_output=True,
                    text=True,
                    timeout=120,
                    check=False,
                )
                self.assertEqual(
                    compilation.returncode,
                    0,
                    compilation.stdout + compilation.stderr,
                )
                self.assertTrue(binary.is_file())
                execution = subprocess.run(
                    [str(binary)],
                    capture_output=True,
                    text=True,
                    timeout=10,
                    check=False,
                )
                self.assertEqual(
                    execution.returncode,
                    0,
                    execution.stdout + execution.stderr,
                )
                self.assertEqual(execution.stdout, "swift-driver-regression\n")
            finally:
                helper.close()

    def test_explicit_developer_directory_is_preserved(self):
        system_environment = dict(os.environ)
        system_environment.pop("DEVELOPER_DIR", None)
        selected = subprocess.run(
            ["/usr/bin/xcode-select", "-p"],
            env=system_environment,
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        self.assertEqual(selected.returncode, 0, selected.stdout + selected.stderr)
        developer_directory = selected.stdout.strip()
        original_developer_directory = os.environ.get("DEVELOPER_DIR")
        os.environ["DEVELOPER_DIR"] = developer_directory
        try:
            with tempfile.TemporaryDirectory(
                prefix="native-selected-toolchain-"
            ) as temporary:
                root = pathlib.Path(temporary)
                helper = NativeUIHelper(root / "evidence", root / "home")
                try:
                    toolchain = helper.timings["toolchain"]
                    self.assertEqual(toolchain["developer_dir"], developer_directory)
                    self.assertEqual(
                        toolchain["developer_directory_source"], "environment"
                    )
                    self.assertTrue(
                        pathlib.Path(toolchain["compiler_invocation"]).is_relative_to(
                            pathlib.Path(developer_directory)
                        )
                    )
                finally:
                    helper.close()
        finally:
            if original_developer_directory is None:
                os.environ.pop("DEVELOPER_DIR", None)
            else:
                os.environ["DEVELOPER_DIR"] = original_developer_directory

    def test_persistent_helper_inspects_real_image_pixels_and_preserves_request_order(
        self,
    ):
        with tempfile.TemporaryDirectory(prefix="native-image-inspect-") as temporary:
            root = pathlib.Path(temporary)
            evidence_root = root.with_name(root.name + "-evidence")
            home = root / "home"
            home.mkdir()
            image = Image.new("RGB", (640, 480), "#15171b")
            drawing = ImageDraw.Draw(image)
            drawing.text(
                (32, 32),
                "Synthetic demo",
                fill="white",
                font=ImageFont.load_default(size=32),
            )
            drawing.rectangle((32, 120, 96, 184), fill="#ffb800")
            drawing.rectangle((128, 120, 192, 184), fill="#00cdff")
            image_path = root / "synthetic-observation.png"
            image.save(image_path)
            with NativeUIHelper(evidence_root, home, timeout=45) as helper:
                observations = []
                for _ in range(2):
                    result = helper.request(
                        "inspect", path=str(image_path), recognize_text=False
                    )
                    observations.append(result)
                    self.assertEqual((result["width"], result["height"]), (640, 480))
                    self.assertEqual(result["text"], [])
                    self.assertEqual(result["controls"], [])
                    self.assertGreater(result["polarity_pixels"]["positive"], 0)
                    self.assertGreater(result["polarity_pixels"]["negative"], 0)
                pixels_only = helper.request(
                    "inspect", path=str(image_path), recognize_text=False
                )
                self.assertEqual(pixels_only["text"], [])
                self.assertEqual(pixels_only["controls"], [])
                self.assertEqual(pixels_only["sha256"], observations[-1]["sha256"])
                self.assertEqual(pixels_only["colors"], observations[-1]["colors"])
                self.assertEqual(
                    pixels_only["polarity_pixels"], observations[-1]["polarity_pixels"]
                )
                self.assertEqual(helper.timings["native_helper_process_count"], 1)
                self.assertEqual(helper.timings["actions"]["inspect"], 3)
            shutil.rmtree(evidence_root)

    def test_console_session_classifier_handles_supported_shapes(self):
        with tempfile.TemporaryDirectory(prefix="native-session-state-") as temporary:
            root = pathlib.Path(temporary)
            helper = NativeUIHelper(root / "evidence", root / "home")
            helper.home.mkdir()
            helper.start()
            states = (
                (None, "unavailable"),
                (
                    {"kCGSSessionOnConsoleKey": True, "kCGSessionLoginDoneKey": True},
                    "unlocked",
                ),
                (
                    {
                        "kCGSSessionOnConsoleKey": True,
                        "kCGSessionLoginDoneKey": True,
                        "CGSSessionScreenIsLocked": True,
                    },
                    "locked",
                ),
                (
                    {
                        "kCGSSessionOnConsoleKey": True,
                        "kCGSessionLoginDoneKey": True,
                        "CGSSessionScreenIsLocked": False,
                    },
                    "unlocked",
                ),
                (
                    {"kCGSSessionOnConsoleKey": False, "kCGSessionLoginDoneKey": True},
                    "unavailable",
                ),
                (
                    {"kCGSSessionOnConsoleKey": True, "kCGSessionLoginDoneKey": False},
                    "unavailable",
                ),
            )
            try:
                for session, expected in states:
                    with self.subTest(expected=expected, session=session):
                        result = helper.request(
                            "classify_session_state", session=session
                        )
                        self.assertEqual(result["state"], expected)
                self.assertEqual(helper.timings["native_helper_process_count"], 1)
            finally:
                helper.close()


if __name__ == "__main__":
    unittest.main()
