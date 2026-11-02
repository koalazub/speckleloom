from __future__ import annotations

import argparse
import hashlib
import json
import os
import pathlib
import select
import subprocess
import sys
import tempfile
import time

from ui_test_native import native_helper
from verify_appearance import assert_gui_unlocked, await_window, capture, run

ROOT = pathlib.Path(__file__).resolve().parent
SCRATCH = pathlib.Path.home() / ".hermes/cache/scratch"


def require_managed_manifest(app: pathlib.Path) -> dict[str, object]:
    manifest_path = app / "Contents/Resources/build.json"
    if manifest_path.is_symlink() or not manifest_path.is_file():
        raise RuntimeError(
            f"Required Nix runtime manifest is missing or not a regular file: {manifest_path}"
        )
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    if (
        not isinstance(manifest, dict)
        or manifest.get("format") != "nix-managed-application-v1"
    ):
        raise RuntimeError(f"Unsupported runtime manifest: {manifest_path}")
    runtime_value = manifest.get("pythonRuntime")
    if not isinstance(runtime_value, str):
        raise RuntimeError(f"Runtime manifest has no Python closure: {manifest_path}")
    runtime = pathlib.Path(runtime_value)
    if not runtime.is_absolute() or runtime.parent != pathlib.Path("/nix/store"):
        raise RuntimeError(f"Invalid declared Python runtime: {runtime_value}")
    return manifest


class Session:
    def __init__(self, app, root, home):
        assert_gui_unlocked()
        self.root, self.home = root, home
        self.channel = root / "channel"
        self.channel.mkdir()
        self.identifier = 0
        self.log = (root / "app.log").open("wb")
        env = {
            "HOME": str(home),
            "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
            "TMPDIR": str(root),
            "LANG": "en_US.UTF-8",
            "PROPHESEE_UI_TEST_DIR": str(self.channel),
            "PROPHESEE_DISABLE_AUTO_PREVIEW": "1",
        }
        self.child = subprocess.Popen(
            [str(app / "Contents/MacOS/prophesee-gpui")],
            env=env,
            cwd=root,
            stdout=self.log,
            stderr=self.log,
        )
        self.await_state(lambda state: state.get("pid") == str(self.child.pid))

    def read(self):
        try:
            return dict(
                line.split("=", 1)
                for line in (self.channel / "evidence.txt").read_text().splitlines()
            )
        except (FileNotFoundError, ValueError):
            return {}

    def await_state(self, check, timeout=12):
        deadline = time.monotonic() + timeout
        state = {}
        directory = os.open(self.channel, os.O_RDONLY)
        queue = select.kqueue()
        changes = select.kevent(
            directory,
            filter=select.KQ_FILTER_VNODE,
            flags=select.KQ_EV_ADD | select.KQ_EV_ENABLE | select.KQ_EV_CLEAR,
            fflags=(
                select.KQ_NOTE_WRITE
                | select.KQ_NOTE_EXTEND
                | select.KQ_NOTE_RENAME
                | select.KQ_NOTE_ATTRIB
            ),
        )
        process_exit = select.kevent(
            self.child.pid,
            filter=select.KQ_FILTER_PROC,
            flags=select.KQ_EV_ADD | select.KQ_EV_ENABLE | select.KQ_EV_CLEAR,
            fflags=select.KQ_NOTE_EXIT,
        )
        try:
            try:
                queue.control([changes, process_exit], 0, 0)
            except OSError:
                if self.child.poll() is None:
                    raise
                state = self.read()
                if check(state):
                    return state
                raise AssertionError(
                    f"App exited {self.child.returncode}: {(self.root / 'app.log').read_text(errors='replace')}"
                ) from None
            state = self.read()
            if self.child.poll() is not None:
                if check(state):
                    return state
                raise AssertionError(
                    f"App exited {self.child.returncode}: {(self.root / 'app.log').read_text(errors='replace')}"
                )
            if check(state):
                return state
            while True:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    break
                if not queue.control(None, 2, remaining):
                    break
                state = self.read()
                if check(state):
                    return state
                if self.child.poll() is not None:
                    raise AssertionError(
                        f"App exited {self.child.returncode}: {(self.root / 'app.log').read_text(errors='replace')}"
                    )
        finally:
            queue.close()
            os.close(directory)
        state = self.read()
        if check(state):
            return state
        if self.child.poll() is not None:
            raise AssertionError(
                f"App exited {self.child.returncode}: {(self.root / 'app.log').read_text(errors='replace')}"
            )
        raise AssertionError(f"App state timed out: {state}")

    def command(self, action, value=""):
        self.identifier += 1
        temporary = self.channel / "request.tmp"
        temporary.write_text(f"{self.identifier}\t{action}\t{value}\n")
        temporary.replace(self.channel / "request.tsv")
        state = self.await_state(lambda state: state.get("id") == str(self.identifier))
        assert not state.get("error"), state
        return state

    def advance_synthetic(self, batches=1):
        state = self.await_state(
            lambda value: (
                value.get("source") == "Synthetic demo"
                and value.get("phase") == "Running"
                and int(value.get("total", 0)) > 0
                and int(value.get("paint_sequence", 0)) > 0
            )
        )
        for _ in range(batches):
            total = int(state["total"])
            paint_sequence = int(state["paint_sequence"])
            paused = state.get("paused") == "true"
            self.command("release_synthetic")
            state = self.await_state(
                lambda value: (
                    int(value.get("total", 0)) > total
                    and (paused or int(value.get("paint_sequence", 0)) > paint_sequence)
                )
            )
        return state

    def quit(self):
        self.command("quit")
        assert self.child.wait(timeout=9) == 0
        self.log.close()

    def cleanup(self):
        if self.child.poll() is None:
            try:
                if self.read().get("phase") in ("Starting", "Running", "Stopping"):
                    self.command("stop_save")
                    self.await_state(
                        lambda state: (
                            state.get("phase")
                            not in ("Starting", "Running", "Stopping")
                        ),
                        timeout=9,
                    )
                self.quit()
            except (AssertionError, OSError, subprocess.SubprocessError) as error:
                print(f"Graceful test cleanup could not complete: {error}", flush=True)
        if self.child.poll() is None:
            self.child.terminate()
            try:
                self.child.wait(timeout=3)
            except subprocess.TimeoutExpired:
                self.child.kill()
                self.child.wait(timeout=2)
        self.log.close()


def rows(path):
    sys.path.insert(0, str(ROOT / "src"))
    from capture_replay import open_replay

    packets, _ = open_replay(path)
    return [
        {"t": str(t), "x": str(x), "y": str(y), "on": str(int(on))}
        for events, _, _ in packets
        for t, x, y, on in zip(events.t, events.x, events.y, events.on, strict=True)
    ]


READBACK = """
import pathlib, sys
from mcap.reader import make_reader
sys.path.insert(0, sys.argv[1])
import binding_bootstrap
from capture_replay import open_replay
path = pathlib.Path(sys.argv[2])
with path.open('rb') as handle:
    reader = make_reader(handle, validate_crcs=True)
    assert reader.get_summary() is not None
    for _ in reader.iter_messages():
        pass
packets, device = open_replay(path)
events = triggers = 0
for batch, edges, _ in packets:
    events += len(batch.t)
    triggers += len(edges.t)
assert events == int(sys.argv[3]) > 0, (events, sys.argv[3])
assert triggers == int(sys.argv[4]), (triggers, sys.argv[4])
print(f'PASS bundled MCAP readback and CRCs events={events} triggers={triggers} bytes={path.stat().st_size} device={device.name}/{device.serial}')
"""


def observe_window(session, label):
    helper = native_helper()
    if helper is None:
        raise RuntimeError("The persistent native UI helper is not active")
    helper.request("activate", pid=session.child.pid)
    owned = await_window(session.child.pid, timeout=5)
    screenshot, evidence = capture(owned["kCGWindowNumber"], label)
    pixels = evidence["polarity_pixels"]
    assert pixels["positive"] + pixels["negative"] > 0, pixels
    return str(screenshot), pixels


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--app",
        type=pathlib.Path,
        default=ROOT / "result/Applications/Prophesee Capture.app",
    )
    parser.add_argument("--camera", action="store_true")
    args = parser.parse_args()
    app = args.app.resolve(strict=True)
    require_managed_manifest(app)
    SCRATCH.mkdir(parents=True, exist_ok=True)
    root = pathlib.Path(tempfile.mkdtemp(prefix="prophesee-gpui-runtime-", dir=SCRATCH))
    home = root / "home"
    home.mkdir()
    destination = root / "recordings"
    destination.mkdir()
    run("/usr/bin/codesign", "--verify", "--deep", "--strict", str(app))
    report = {
        "app": str(app),
        "executable_sha256": hashlib.sha256(
            (app / "Contents/MacOS/prophesee-gpui").read_bytes()
        ).hexdigest(),
        "worker_sha256": hashlib.sha256(
            (app / "Contents/MacOS/capture_native").read_bytes()
        ).hexdigest(),
        "source": "Camera" if args.camera else "Synthetic demo",
        "evidence_directory": str(root),
    }
    session = Session(app, root, home)
    try:
        session.command("settings_output", str(destination))
        session.command("settings_accumulation", "20")
        session.command("close_settings")
        session.command("start_camera" if args.camera else "start_synthetic")
        if not args.camera:
            session.advance_synthetic(4)
        live = session.await_state(
            lambda state: (
                state.get("phase") == "Running"
                and int(state.get("paint_sequence", 0)) >= 5
                and int(state.get("total", 0)) > 0
            )
        )
        assert live["source"] == report["source"], live
        assert not list(destination.iterdir()), (
            "Preview-only capture created a recording"
        )
        report["live"] = live
        processes = subprocess.check_output(
            ["/bin/ps", "-axo", "pid,ppid,command"], text=True
        )
        children = [
            line.strip()
            for line in processes.splitlines()[1:]
            if len(line.split(None, 2)) == 3
            and line.split(None, 2)[1] == str(session.child.pid)
        ]
        report["capture_processes"] = children
        if args.camera:
            assert len(children) == 1 and "capture_native" in children[0], children
        report["screenshot"], report["polarity_pixels"] = observe_window(
            session, f"native-live-{session.child.pid}"
        )
        session.command("pause_preview")
        frozen = session.await_state(lambda state: state.get("paused") == "true")
        if not args.camera:
            session.advance_synthetic()
        paused = session.await_state(
            lambda state: int(state.get("total", 0)) > int(frozen["total"])
        )
        assert paused["paint_sequence"] == frozen["paint_sequence"], (frozen, paused)
        session.command("resume_preview")
        if not args.camera:
            session.advance_synthetic()
        resumed = session.await_state(
            lambda state: (
                state.get("paused") == "false"
                and int(state.get("paint_sequence", 0)) > int(paused["paint_sequence"])
            )
        )
        session.command("start_recording")
        active = session.await_state(
            lambda state: state.get("recording_phase") == "Some(Recording)"
        )
        recording = pathlib.Path(active["recording"])
        assert recording.is_file()
        if not args.camera:
            session.advance_synthetic(3)
        session.await_state(
            lambda state: (
                int(state.get("total", 0)) >= int(active["total"]) + 2500
                and int(state.get("paint_sequence", 0)) > int(active["paint_sequence"])
            )
        )
        session.command("stop_recording")
        saved = session.await_state(
            lambda state: (
                state.get("recording_phase") == "Some(Completed)"
                and state.get("recording_finalized") == "true"
            )
        )
        assert recording.stat().st_size == int(saved["bytes"]), saved
        resources = app / "Contents/Resources"
        readback = run(
            str(resources / "python/bin/python3"),
            "-I",
            "-B",
            "-c",
            READBACK,
            str(resources),
            str(recording),
            saved["recorded_events"],
            saved["recorded_triggers"],
        )
        if not args.camera:
            session.advance_synthetic()
        after_recording = session.await_state(
            lambda state: (
                int(state.get("total", 0)) > int(saved["total"])
                and int(state.get("paint_sequence", 0)) > int(saved["paint_sequence"])
            )
        )
        session.command("stop_save")
        terminal = session.await_state(lambda state: state.get("phase") == "Completed")
        assert int(terminal["bytes"]) == recording.stat().st_size, terminal
        original_hash = hashlib.sha256(recording.read_bytes()).hexdigest()
        session.command("replay", str(recording))
        replay = session.await_state(
            lambda state: (
                state.get("source") == "Replay"
                and state.get("phase") == "Running"
                and state.get("replay_analysis_ready") == "true"
                and int(state.get("total", 0)) == int(saved["recorded_events"])
                and int(state.get("paint_sequence", 0)) > 0
            )
        )
        assert int(replay["total"]) == int(saved["recorded_events"]), (replay, saved)
        assert int(replay["replay_analysis_generation"]) > 0, replay
        assert hashlib.sha256(recording.read_bytes()).hexdigest() == original_hash
        session.command("stop_save")
        replay_stopped = session.await_state(
            lambda state: state.get("phase") == "Completed"
        )
        assert replay_stopped["replay_analysis_ready"] == "false", replay_stopped
        report.update(
            {
                "pid": session.child.pid,
                "resumed": resumed,
                "recording": saved,
                "preview_after_recording": after_recording,
                "replay": replay,
                "replay_stopped": replay_stopped,
                "recording_sha256": original_hash,
                "readback": readback,
            }
        )
        session.quit()
        run("/usr/bin/codesign", "--verify", "--deep", "--strict", str(app))
        report["result"] = "PASS"
    except BaseException as error:
        report["result"] = "FAIL"
        report["error"] = str(error)
        raise
    finally:
        session.cleanup()
        report_path = root / "report.json"
        report_path.write_text(json.dumps(report, indent=2) + "\n")
        print(f"GPUI runtime report: {report_path}", flush=True)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
