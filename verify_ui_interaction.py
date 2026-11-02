"""Verify visible controls, narrow scrolling, event pixels and live appearance.

Uses an isolated app session and labeled synthetic data. Restores the
original macOS appearance. Color tolerance allows screenshot color management.
"""

import argparse
import hashlib
import json
import math
import pathlib
import re
import shutil
import tempfile
import time
from types import SimpleNamespace

from tools.jev_visual_judge import locate_control
from tools.jev_visual_judge import run_cli as run_jev_judgment
from ui_test_native import (
    NativeHelperBlocked,
    NativeUIHelper,
    install_native_helper,
    native_helper,
    start_owned_child,
    terminate_owned_child,
)
from verify_appearance import (
    assert_palette_colors,
    await_window,
    capture,
    dark_mode,
    run,
    windows,
)
from verify_gpui_runtime import READBACK, Session, require_managed_manifest, rows

ROOT = pathlib.Path(__file__).resolve().parent
SCRATCH = pathlib.Path.home() / ".hermes/cache/scratch"


REPLAY_FIXTURE = """
import hashlib
import json
import pathlib
import sys

import numpy as np

sys.path.insert(0, sys.argv[1])
import binding_bootstrap
import capture_data

path = pathlib.Path(sys.argv[2])
width = 160
height = 80
start = 1_708_000
end = 66_451_259
span = end - start
times = []
x_values = []
y_values = []
polarities = []
for group in range(9):
    anchor = start + span * group // 8
    group_start = max(start, min(anchor - 12_000, end - 23_000))
    for sample in range(24):
        times.append(group_start + sample * 1_000)
        x_values.append(10 + group * 17 + sample % 4 * 2)
        y_values.append(4 + group * 7 + sample // 4 * 2)
        polarities.append(sample % 2 == 0)
events = capture_data.EventBatch(
    np.asarray(times, dtype=np.uint64),
    np.asarray(x_values, dtype=np.uint16),
    np.asarray(y_values, dtype=np.uint16),
    np.asarray(polarities, dtype=np.bool_),
)
trigger_offsets = tuple(
    span * fraction_sixteenths // 16
    for fraction_sixteenths in (0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 14, 15, 16)
)
triggers = capture_data.TriggerBatch(
    np.asarray([start + offset for offset in trigger_offsets], dtype=np.uint64),
    np.asarray([index % 4 for index in range(len(trigger_offsets))], dtype=np.uint8),
    np.asarray([index % 2 == 0 for index in range(len(trigger_offsets))], dtype=np.bool_),
)
sink = capture_data.RecordingSink(
    path,
    "Replay interaction fixture",
    "replay-interaction-fixture",
    width,
    height,
    "synthetic",
)
try:
    sink.submit("/events", int(events.t[-1]), events.encode())
    sink.submit("/triggers", int(triggers.t[-1]), triggers.encode())
finally:
    sink.finish()
print(
    json.dumps(
        {
            "events": events.count,
            "triggers": len(triggers.t),
            "start_sensor_time_us": start,
            "end_sensor_time_us_inclusive": end,
            "source_sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
        },
        sort_keys=True,
    )
)
"""

CLIP_READBACK = """
import hashlib
import json
import pathlib
import sys

from mcap.reader import make_reader

sys.path.insert(0, sys.argv[1])
import binding_bootstrap
import capture_replay

source_path = pathlib.Path(sys.argv[2])
output_path = pathlib.Path(sys.argv[3])
expected_source_hash = sys.argv[4]
start = int(sys.argv[5])
end = int(sys.argv[6])

def sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(64 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()

def read_container(path):
    with path.open("rb") as stream:
        reader = make_reader(stream, validate_crcs=True)
        assert reader.get_summary() is not None, path
        for _ in reader.iter_messages():
            pass
        metadata = {record.name: dict(record.metadata) for record in reader.iter_metadata()}
    packets, device = capture_replay.open_replay(path)
    event_rows = []
    trigger_rows = []
    for events, triggers, _frame in packets:
        event_rows.extend(
            (int(t), int(x), int(y), bool(on))
            for t, x, y, on in zip(events.t, events.x, events.y, events.on, strict=True)
        )
        trigger_rows.extend(
            (int(t), int(identifier), bool(rising))
            for t, identifier, rising in zip(
                triggers.t, triggers.ids, triggers.rising, strict=True
            )
        )
    return event_rows, trigger_rows, device, metadata

source_hash_before = sha256(source_path)
assert source_hash_before == expected_source_hash
source_events, source_triggers, source_device, _source_metadata = read_container(source_path)
clip_events, clip_triggers, clip_device, clip_metadata = read_container(output_path)
assert source_device == clip_device
expected_events = [row for row in source_events if start <= row[0] < end]
expected_triggers = [row for row in source_triggers if start <= row[0] < end]
assert expected_events and expected_triggers
assert clip_events == expected_events, (len(clip_events), len(expected_events))
assert clip_triggers == expected_triggers, (len(clip_triggers), len(expected_triggers))
assert any(row[0] == start for row in source_events)
assert any(row[0] == end for row in source_events)
assert any(row[0] == start for row in source_triggers)
assert any(row[0] == end for row in source_triggers)
assert any(row[0] == start for row in clip_events)
assert any(row[0] == start for row in clip_triggers)
assert all(row[0] != end for row in clip_events)
assert all(row[0] != end for row in clip_triggers)
assert {row[3] for row in clip_events} == {False, True}
provenance = clip_metadata["clip_provenance"]
assert provenance["selection_start_sensor_time_us"] == str(start)
assert provenance["selection_end_sensor_time_us_exclusive"] == str(end)
assert provenance["selection_semantics"] == "start_inclusive_end_exclusive"
assert clip_metadata["run_stats"]["events_total"] == str(len(expected_events))
assert clip_metadata["run_stats"]["triggers_total"] == str(len(expected_triggers))
source_hash_after = sha256(source_path)
assert source_hash_after == source_hash_before
print(
    json.dumps(
        {
            "source_sha256": source_hash_after,
            "output_sha256": sha256(output_path),
            "events": len(clip_events),
            "triggers": len(clip_triggers),
            "start_sensor_time_us": start,
            "end_sensor_time_us_exclusive": end,
            "output_bytes": output_path.stat().st_size,
            "crc_validated": True,
            "source_unchanged": True,
        },
        sort_keys=True,
    )
)
"""

PICK_REPLAY_FILE = """
on run argv
  tell application "System Events"
    keystroke "g" using {command down, shift down}
    keystroke (item 1 of argv)
    key code 36
    key code 36
  end tell
end run
"""


class PointerDrag:
    def __init__(self, helper, pid, x, y):
        self.helper = helper
        self.pid = int(pid)
        self.released = False
        self.closed = False
        result = helper.request("drag_start", pid=self.pid, x=float(x), y=float(y))
        if result.get("action") != "down" or result.get("held") is not True:
            raise AssertionError(f"Native helper did not hold pointer input: {result}")

    def move(self, x, y):
        if self.closed or self.released:
            raise RuntimeError("Drag helper is not holding the pointer")
        result = self.helper.request("drag_move", pid=self.pid, x=float(x), y=float(y))
        if result.get("action") != "moved" or result.get("held") is not True:
            raise AssertionError(
                f"Native helper did not retain the held drag: {result}"
            )

    def release(self):
        if self.closed:
            return
        result = self.helper.request("drag_end")
        if result.get("action") != "up" or result.get("released") is not True:
            raise AssertionError(f"Native helper did not release the pointer: {result}")
        self.released = True
        self.closed = True

    def close(self):
        if self.closed:
            return
        try:
            result = self.helper.request("drag_end")
            if result.get("released") is True:
                self.released = True
            elif self.process_alive():
                raise AssertionError(
                    f"Native helper did not release the pointer during cleanup: {result}"
                )
        finally:
            self.closed = True

    def process_alive(self):
        return self.helper.process is not None and self.helper.process.poll() is None

    def __enter__(self):
        return self

    def __exit__(self, exception_type, _exception, _traceback):
        try:
            self.close()
        except Exception:
            if exception_type is None:
                raise


def replay_track_point(state, fraction, desktop_bounds):
    left = float(state["replay_track_left"])
    top = float(state["replay_track_top"])
    width = float(state["replay_track_width"])
    height = float(state["replay_track_height"])
    assert width > 0 and height > 0, state
    client_top_inset = float(state["window_height"]) - float(state["viewport_height"])
    assert client_top_inset >= 0, state
    x = float(state["window_x"]) + left + width * fraction
    y = float(state["window_y"]) + client_top_inset + top + height / 2
    assert desktop_bounds[0] <= x < desktop_bounds[2]
    assert desktop_bounds[1] <= y < desktop_bounds[3]
    return x, y


def replay_track_signature(state):
    return tuple(
        float(state[name])
        for name in (
            "window_x",
            "window_y",
            "window_height",
            "viewport_height",
            "replay_track_left",
            "replay_track_top",
            "replay_track_width",
            "replay_track_height",
        )
    )


def verify_replay_scrub_move(session, previous, fraction, stable_track, desktop_bounds):
    start = int(previous["replay_start"])
    end = int(previous["replay_end"])
    expected = round(start + (end - start) * fraction)
    previous_sequence = int(previous["paint_sequence"])
    previous_digest = previous["painted_frame_digest"]

    def has_new_painted_target(state):
        try:
            return (
                state.get("replay_scrubbing") == "true"
                and state.get("replay_scrub_target")
                and state.get("replay_cursor")
                and state.get("painted_sensor_clock_us")
                and int(state.get("paint_sequence", 0)) > previous_sequence
                and state.get("painted_frame_digest") != previous_digest
                and state["painted_sensor_clock_us"]
                == state["replay_cursor"]
                == state["replay_scrub_target"]
            )
        except (KeyError, TypeError, ValueError):
            return False

    state = session.await_state(has_new_painted_target, timeout=8)
    target = int(state["replay_scrub_target"])
    cursor = int(state["replay_cursor"])
    painted = int(state["painted_sensor_clock_us"])
    tolerance = max(
        2, math.ceil((end - start) / float(state["replay_track_width"])) + 1
    )
    assert abs(target - expected) <= tolerance, (target, expected, tolerance)
    assert cursor == painted == target, state
    assert state.get("replay_scrubbing") == "true", state
    assert int(state["paint_sequence"]) > previous_sequence, state
    assert state["painted_frame_digest"] != previous_digest, state
    assert all(
        math.isclose(current, original, abs_tol=0.25)
        for current, original in zip(
            replay_track_signature(state), stable_track, strict=True
        )
    ), (state, stable_track)
    replay_track_point(state, fraction, desktop_bounds)
    return state


def capture_replay_event_pixels(screenshot, root, label):
    import io

    import numpy as np
    from PIL import Image, ImageCms

    with Image.open(screenshot) as opened:
        image = opened.convert("RGB")
        profile_bytes = opened.info.get("icc_profile")
        if profile_bytes:
            image = ImageCms.profileToProfile(
                image,
                ImageCms.ImageCmsProfile(io.BytesIO(profile_bytes)),
                ImageCms.createProfile("sRGB"),
                outputMode="RGB",
            )
    pixels = np.asarray(image, dtype=np.uint8)
    red = pixels[:, :, 0].astype(np.int32)
    green = pixels[:, :, 1].astype(np.int32)
    blue = pixels[:, :, 2].astype(np.int32)
    positive = (red >= 64) & (blue <= 2) & (np.abs(green * 255 - red * 184) <= 510)
    negative = (blue >= 64) & (red <= 2) & (np.abs(green * 255 - blue * 205) <= 510)
    mask = np.where(positive, 1, np.where(negative, 2, 0)).astype(np.uint8)
    rows, columns = np.nonzero(mask)
    assert len(rows) and positive.any() and negative.any(), (
        screenshot,
        int(positive.sum()),
        int(negative.sum()),
    )
    bounds = (
        int(columns.min()),
        int(rows.min()),
        int(columns.max()) + 1,
        int(rows.max()) + 1,
    )
    crop_path = root / f"{label}-event-pixels.png"
    image.crop(bounds).save(crop_path)
    return {
        "path": str(crop_path),
        "positive": int(positive.sum()),
        "negative": int(negative.sum()),
        "mask_sha256": hashlib.sha256(mask.tobytes()).hexdigest(),
    }


FOCUSED_SCENARIOS = (
    "layout",
    "diagnostics",
    "telemetry",
    "recording",
    "replay-drag",
    "clipping",
    "settings",
)


def scenario_plan(selection):
    if selection == "all":
        return ("all",)
    if selection == "preflight":
        return ()
    if selection in FOCUSED_SCENARIOS:
        return (selection,)
    raise ValueError(f"Unknown UI scenario: {selection}")


def text_from_evidence(evidence):
    return " ".join(item["text"] for item in evidence.get("text", []))


def record_checkpoint(context, name, state=None, artifact=None):
    if state is None:
        state = context.session.command("status")
    checkpoint = {
        "name": name,
        "source": state.get("source", "unknown"),
        "phase": state.get("phase", "unknown"),
        "request_id": state.get("id", ""),
        "artifact": artifact
        if artifact is not None
        else getattr(context, "active_artifact", {}),
    }
    context.checkpoints.append(checkpoint)
    del context.checkpoints[:-16]
    return state


def configure_preview(context, viewport=(1100, 800)):
    session = context.session
    session.command("settings_output", str(context.destination))
    session.command("settings_accumulation", "20")
    session.command("close_settings")
    context.helper.request("activate", pid=session.child.pid)
    context.resize_main(*viewport)
    owned = context.place_owned(context.own_window())
    _, source_controls = context.capture("scenario-source-entry", owned)
    context.click("Synthetic demo", source_controls, owned)
    selected = session.await_state(
        lambda state: state.get("selected_source") == "Synthetic demo"
    )
    assert session.command("status")["phase"] == "Idle", selected
    _, selected_controls = context.capture("scenario-source-selected", owned)
    assert any(
        "Start synthetic preview" in item["text"] for item in selected_controls["text"]
    ), selected_controls["text"]
    context.click("Start synthetic preview", selected_controls, owned)
    running = session.await_state(
        lambda state: (
            state.get("source") == "Synthetic demo"
            and state.get("phase") == "Running"
            and int(state.get("total", 0)) > 0
        )
    )
    running = session.advance_synthetic(4)
    assert not list(context.destination.iterdir()), "Preview created a recording"
    context.active_artifact = {
        "kind": "source",
        "source": "Synthetic demo",
        "recording_created": False,
    }
    record_checkpoint(context, "synthetic-preview-running", running)
    return context.place_owned(context.own_window())


def run_layout_scenario(context):
    session = context.session
    original = dark_mode()
    try:
        context.helper.request("activate", pid=session.child.pid)
        minimum = context.resize_main(640, 480)
        owned = context.place_owned(context.own_window())
        bounds = owned["kCGWindowBounds"]
        assert bounds["Width"] > 0 and bounds["Height"] > 0, bounds
        assert minimum["viewport_width"] == "640"
        assert minimum["viewport_height"] == "480"
        for value, label, background, surface in (
            (False, "scenario-layout-light", "f1f3f6", "ffffff"),
            (True, "scenario-layout-dark", "15171b", "202329"),
        ):
            dark_mode(value)
            assert dark_mode() == value, "macOS appearance did not change"
            _, evidence = context.capture(label, owned)
            assert_palette_colors(evidence, background, surface)
            for text in (
                "Camera",
                "Synthetic demo",
                "Start camera preview",
                "Event preview",
                "Camera controls",
            ):
                assert any(
                    text.lower() in item["text"].lower() for item in evidence["text"]
                ), (text, evidence["text"])
        assert session.command("status")["phase"] == "Idle", (
            "The software verifier must never start camera capture"
        )
        configure_preview(context, (640, 480))
        _, preview = context.capture("scenario-layout-preview", owned)
        assert any("Event preview" in item["text"] for item in preview["text"])
        assert preview["polarity_pixels"]["positive"] > 0
        assert preview["polarity_pixels"]["negative"] > 0
        context.click("Pause preview", preview, owned)
        frozen = session.await_state(lambda state: state.get("paused") == "true")
        paused = session.advance_synthetic()
        assert paused["paint_sequence"] == frozen["paint_sequence"], (frozen, paused)
        assert int(paused["total"]) > int(frozen["total"]), (frozen, paused)
        _, paused_controls = context.capture("scenario-layout-paused", owned)
        context.click("Resume preview", paused_controls, owned)
        session.await_state(lambda state: state.get("paused") == "false")
        resumed = session.advance_synthetic()
        assert int(resumed["paint_sequence"]) > int(paused["paint_sequence"])
        record_checkpoint(context, "preview-pause-resume", resumed)
        wide = context.resize_main(1100, 800)
        assert wide["viewport_width"] == "1100"
        owned = context.place_owned(context.own_window())
        _, wide_evidence = context.capture("scenario-layout-wide", owned)
        assert any("Setup" in item["text"] for item in wide_evidence["text"])
        assert any("Event preview" in item["text"] for item in wide_evidence["text"])
        assert wide_evidence["polarity_pixels"]["positive"] > 0
        assert wide_evidence["polarity_pixels"]["negative"] > 0
        context.resize_main(640, 480)
        owned = context.place_owned(context.own_window())
        bounds = owned["kCGWindowBounds"]
        context.helper.request(
            "scroll",
            pid=session.child.pid,
            x=bounds["X"] + bounds["Width"] * 0.75,
            y=bounds["Y"] + bounds["Height"] * 0.65,
            lines=-35,
        )
        _, setup = context.capture("scenario-layout-minimum-setup", owned)
        for label in (
            "Setup",
            "DEVICE",
            "DESTINATION",
            "Open recording for replay",
            "Stop preview",
        ):
            assert any(
                label.lower() in item["text"].lower() for item in setup["text"]
            ), (label, setup["text"])
        context.click("Stop preview", setup, owned)
        stopped = session.await_state(lambda state: state.get("phase") == "Completed")
        record_checkpoint(context, "preview-stopped", stopped)
        print(
            "PASS focused layout, appearance, scrolling, event pixels and preview controls",
            flush=True,
        )
    finally:
        dark_mode(original)
        assert dark_mode() == original


def run_recording_scenario(context):
    session = context.session
    owned = configure_preview(context)
    _, preview = context.capture("scenario-recording-preview", owned)
    context.click("Start recording", preview, owned)
    active = session.await_state(
        lambda state: state.get("recording_phase") == "Some(Recording)"
    )
    recording = pathlib.Path(active["recording"])
    assert recording.is_file(), recording
    assert recording.resolve(strict=True).is_relative_to(
        context.destination.resolve(strict=True)
    ), recording
    session.advance_synthetic(3)
    progress = session.await_state(
        lambda state: (
            state.get("recording_phase") == "Some(Recording)"
            and int(state.get("recorded_events", 0)) > 0
            and int(state.get("bytes", 0)) > 0
        )
    )
    assert int(progress["recorded_events"]) >= int(active.get("recorded_events", 0))
    _, recording_controls = context.capture("scenario-recording-active", owned)
    context.click("Stop recording", recording_controls, owned)
    saved = session.await_state(
        lambda state: (
            state.get("recording_phase") == "Some(Completed)"
            and state.get("recording_finalized") == "true"
        )
    )
    recorded_rows = rows(recording)
    assert len(recorded_rows) == int(saved["recorded_events"]) > 0
    assert recording.stat().st_size == int(saved["bytes"])
    resources = context.app / "Contents/Resources"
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
    after_recording = session.advance_synthetic()
    assert after_recording["phase"] == "Running"
    assert int(after_recording["total"]) > int(saved["total"])
    record_checkpoint(
        context,
        "recording-finalized",
        saved,
        {
            "kind": "mcap-recording",
            "path": str(recording.resolve(strict=True)),
            "sha256": hashlib.sha256(recording.read_bytes()).hexdigest(),
            "events": len(recorded_rows),
            "bytes": recording.stat().st_size,
        },
    )
    print(
        "PASS preview-only, recording progress, finalization and MCAP readback:",
        readback,
        flush=True,
    )


def run_telemetry_scenario(context):
    session = context.session
    owned = configure_preview(context)
    baseline = session.command("status")
    baseline_evidence_path, baseline_evidence = context.capture(
        "scenario-telemetry-initial", owned
    )
    initial_text = text_from_evidence(baseline_evidence)
    assert "Telemetry" in initial_text, initial_text
    assert "Total events" in initial_text, initial_text
    assert "Event rate" in initial_text, initial_text
    state = session.advance_synthetic(12)
    assert int(state["total"]) > int(baseline["total"]), (baseline, state)
    published_path, published = context.capture("scenario-telemetry-published", owned)
    published_text = text_from_evidence(published)
    assert "Total events" in published_text, published_text
    event_count_pattern = r"(?:\d+(?:\.\d+)?\s*(?:k|M|G|T|P|E)?\s+events?)"
    initial_counts = re.findall(event_count_pattern, initial_text)
    published_counts = re.findall(event_count_pattern, published_text)
    assert initial_counts and published_counts, published_text
    assert initial_counts[-1] != published_counts[-1], (
        initial_counts,
        published_counts,
    )
    assert re.search(
        r"(?:<0\.1|\d+(?:\.\d+)?)\s*(?:Hz|kHz|MHz|GHz|THz)\b", published_text
    ), published_text
    context.click("Show technical details", published, owned)
    _, details = context.capture("scenario-telemetry-details", owned)
    detail_text = text_from_evidence(details)
    for label in (
        "Event totals and delivery",
        "Delivery latency",
        "Acquisition backlog",
        "Dropped packets",
        "Recording details",
        "Accumulation interval",
    ):
        assert label in detail_text, (label, detail_text)
    context.active_artifact = {
        "kind": "screenshot",
        "path": str(published_path),
        "sha256": hashlib.sha256(published_path.read_bytes()).hexdigest(),
    }
    record_checkpoint(context, "telemetry-published", state)
    print(
        "PASS synthetic-source telemetry publication and human-scaled values:",
        baseline_evidence_path,
        state.get("total"),
        flush=True,
    )


def run_settings_scenario(context):
    session = context.session
    session.command("settings_output", str(context.destination))
    session.command("settings_accumulation", "20")
    session.command("close_settings")
    context.resize_main(1100, 800)
    owned = context.place_owned(context.own_window())
    session.command("open_settings")
    settings_window = await_window(
        session.child.pid,
        title="Settings",
        excluding=[owned["kCGWindowNumber"]],
        timeout=8,
    )
    session.command("resize_settings", "520x580")
    settings_window = next(
        window
        for window in windows()
        if window["kCGWindowNumber"] == settings_window["kCGWindowNumber"]
    )
    settings_window = context.place_owned(settings_window, "Settings")
    _, settings = context.capture("scenario-settings", settings_window)
    for text in (
        "Recording",
        "Preview",
        "20 ms",
        "50 ms",
        "100 ms",
        "Fit preview to window",
    ):
        assert any(text.lower() in item["text"].lower() for item in settings["text"]), (
            text,
            settings["text"],
        )
    context.click("100 ms", settings, settings_window)
    session.await_state(lambda state: state.get("accumulation") == "100")
    context.click("Fit preview to window", settings, settings_window)
    session.await_state(lambda state: state.get("fit") == "false")
    session.command("close_settings")
    context.helper.request("activate", pid=session.child.pid)
    _, controls_entry = context.capture("scenario-camera-controls-entry", owned)
    existing_window_ids = {
        item["kCGWindowNumber"]
        for item in windows()
        if item.get("kCGWindowOwnerPID") == session.child.pid
    }
    context.click("Camera controls", controls_entry, owned)
    device_window = await_window(
        session.child.pid,
        title="Camera controls",
        excluding=existing_window_ids,
        timeout=8,
    )
    device_window = context.place_owned(device_window, "Camera controls")
    context.helper.request("key", pid=session.child.pid, key="tab")
    context.helper.request("key", pid=session.child.pid, key="space")
    _, expanded = context.capture("scenario-controls-keyboard-expanded", device_window)
    assert any(
        "Hide advanced bias registers" in item["text"] for item in expanded["text"]
    ), expanded["text"]
    context.click("Hide advanced bias registers", expanded, device_window)
    _, collapsed = context.capture("scenario-controls-pointer-collapsed", device_window)
    assert any(
        "Show advanced bias registers" in item["text"] for item in collapsed["text"]
    ), collapsed["text"]
    context.helper.request(
        "resize",
        pid=session.child.pid,
        width=640,
        height=720,
        title="Camera controls",
    )
    device_window = next(
        item
        for item in windows()
        if item["kCGWindowNumber"] == device_window["kCGWindowNumber"]
    )
    device_window = context.place_owned(device_window, "Camera controls")
    bounds = device_window["kCGWindowBounds"]
    context.helper.request(
        "scroll",
        pid=session.child.pid,
        x=bounds["X"] + bounds["Width"] / 2,
        y=bounds["Y"] + bounds["Height"] / 2,
        lines=60,
    )
    _, narrow_controls = context.capture("scenario-controls-narrow", device_window)
    assert bounds["Width"] == 640, bounds
    for label in ("Camera controls", "ON/OFF thresholds"):
        assert any(label in item["text"] for item in narrow_controls["text"]), (
            label,
            narrow_controls["text"],
        )
    context.helper.request("key", pid=session.child.pid, key="w", command=True)
    session.await_state(
        lambda _: (
            not any(
                item["kCGWindowNumber"] == device_window["kCGWindowNumber"]
                for item in windows()
            )
        ),
        timeout=5,
    )
    preferences = context.home / (
        "Library/Application Support/Prophesee Capture/settings.conf"
    )
    persisted = session.await_state(
        lambda _: (
            preferences.is_file()
            and "accumulation_ms=100" in preferences.read_text()
            and "fit_to_window=false" in preferences.read_text()
        )
    )
    record_checkpoint(
        context,
        "settings-persisted",
        persisted,
        {
            "kind": "settings-file",
            "path": str(preferences),
            "accumulation_ms": "100",
            "fit_to_window": False,
        },
    )
    session.quit()
    relaunch = context.root / "relaunch"
    relaunch.mkdir()
    reloaded = Session(context.app, relaunch, context.home)
    try:
        restored = reloaded.command("status")
        assert restored["phase"] == "Idle", restored
        assert restored["accumulation"] == "100", restored
        assert restored["fit"] == "false", restored
        assert restored["output"] == str(context.destination), restored
        reloaded.quit()
        assert reloaded.child.poll() is not None
        print("PASS actual Settings controls and persisted preferences", flush=True)
    finally:
        reloaded.cleanup()


def create_replay_fixture(context, label):
    resources = context.app / "Contents/Resources"
    replay_source = context.root / f"{label}.mcap"
    fixture = json.loads(
        run(
            str(resources / "python/bin/python3"),
            "-I",
            "-B",
            "-c",
            REPLAY_FIXTURE,
            str(resources),
            str(replay_source),
        )
    )
    assert fixture["events"] == 216 and fixture["triggers"] == 14, fixture
    assert (
        fixture["end_sensor_time_us_inclusive"] - fixture["start_sensor_time_us"]
        >= 300_000
    ), fixture
    source_hash = fixture["source_sha256"]
    assert hashlib.sha256(replay_source.read_bytes()).hexdigest() == source_hash
    context.active_artifact = {
        "kind": "mcap-replay-input",
        "path": str(replay_source),
        "sha256": source_hash,
        "events": fixture["events"],
        "triggers": fixture["triggers"],
    }
    return replay_source, fixture, source_hash


def open_replay_file(context, replay_source, label):
    session = context.session
    context.resize_main(1100, 800)
    owned = context.place_owned(context.own_window())
    _, picker = context.capture(f"{label}-picker", owned)
    arguments = context.prepare_click("Open recording for replay…", picker, owned)
    picker_process, activation = start_owned_child(
        session.child.pid,
        "Choose an MCAP event-camera recording",
        lambda: context.helper.request("activate_jev_control", **arguments),
    )
    try:
        picker_window = context.helper.await_window(picker_process.pid)
        context.helper.request("activate", pid=picker_process.pid)
        print(
            "REPLAY PICKER ACTIVATION "
            + json.dumps(
                {"control": activation, "picker": picker_window}, sort_keys=True
            ),
            flush=True,
        )
        run("/usr/bin/osascript", "-e", PICK_REPLAY_FILE, str(replay_source))
        replay = session.await_state(
            lambda state: (
                state.get("source") == "Replay"
                and state.get("phase") == "Running"
                and state.get("replay_analysis_ready") == "true"
                and int(state.get("replay_analysis_generation", 0)) > 0
                and int(state.get("frame", 0)) > 0
                and state.get("frame") == state.get("paint_sequence")
                and state.get("painted_frame_digest")
                and state.get("painted_sensor_clock_us")
                and state.get("replay_cursor")
                and state.get("replay_track_width")
            ),
            timeout=20,
        )
    finally:
        terminate_owned_child(picker_process)
    record_checkpoint(context, f"{label}-analysis-ready", replay)
    return replay, context.place_owned(context.own_window())


def seek_replay_fraction(context, state, fraction, label):
    start = int(state["replay_start"])
    end = int(state["replay_end"])
    expected = round(start + (end - start) * fraction)
    current_cursor = int(state["replay_cursor"])
    current_fraction = (current_cursor - start) / (end - start)
    current_fraction = min(1.0, max(0.0, current_fraction))
    stable_track = replay_track_signature(state)
    with PointerDrag(
        context.helper,
        context.session.child.pid,
        *replay_track_point(state, current_fraction, context.desktop_bounds),
    ) as drag:
        current = verify_replay_scrub_move(
            context.session,
            state,
            current_fraction,
            stable_track,
            context.desktop_bounds,
        )
        if not math.isclose(current_fraction, fraction, abs_tol=1e-6):
            drag.move(*replay_track_point(current, fraction, context.desktop_bounds))
            current = verify_replay_scrub_move(
                context.session,
                current,
                fraction,
                stable_track,
                context.desktop_bounds,
            )
        drag.release()
    target = int(current["replay_scrub_target"])
    assert target == expected, (target, expected)
    released = context.session.await_state(
        lambda value: (
            value.get("replay_scrubbing") == "false"
            and value.get("replay_request_pending") == "false"
            and value.get("replay_playing") == "false"
            and value.get("replay_cursor") == str(target)
            and value.get("painted_sensor_clock_us") == str(target)
        ),
        timeout=8,
    )
    assert released["painted_frame_digest"] == current["painted_frame_digest"]
    record_checkpoint(context, f"{label}-released", released)
    return released


def exercise_replay_drag(context, replay, owned):
    session = context.session
    start = int(replay["replay_start"])
    end = int(replay["replay_end"])
    _, controls = context.capture("scenario-replay-playback-entry", owned)
    assert any(
        item["text"].lower() in {"play", "pause"} for item in controls["controls"]
    ), controls["controls"]
    if replay["replay_playing"] == "true":
        context.click("Pause", controls, owned)
        replay = session.await_state(
            lambda state: state.get("replay_playing") == "false"
        )
    else:
        context.click("Play", controls, owned)
        session.await_state(lambda state: state.get("replay_playing") == "true")
        _, playing_controls = context.capture("scenario-replay-playing", owned)
        context.click("Pause", playing_controls, owned)
        replay = session.await_state(
            lambda state: state.get("replay_playing") == "false"
        )
    assert replay["replay_playing"] == "false", replay
    stable_track = replay_track_signature(replay)
    held_screenshots = []
    continuous_moves = (
        0.25,
        0.375,
        0.5,
        0.625,
        0.75,
        0.875,
        0.75,
        0.625,
        0.5,
        0.375,
        0.25,
        0.125,
    )
    increasing = sum(
        right > left
        for left, right in zip((0.125, *continuous_moves), continuous_moves)
    )
    decreasing = sum(
        right < left
        for left, right in zip((0.125, *continuous_moves), continuous_moves)
    )
    assert increasing >= 3 and decreasing >= 3
    with PointerDrag(
        context.helper,
        session.child.pid,
        *replay_track_point(replay, 0.125, context.desktop_bounds),
    ) as drag:
        current = verify_replay_scrub_move(
            session, replay, 0.125, stable_track, context.desktop_bounds
        )
        for index, fraction in enumerate(continuous_moves):
            drag.move(*replay_track_point(current, fraction, context.desktop_bounds))
            current = verify_replay_scrub_move(
                session, current, fraction, stable_track, context.desktop_bounds
            )
            if index in (1, 7):
                screenshot, visible = context.capture(
                    f"replay-held-{index}-{session.child.pid}", owned
                )
                assert visible["polarity_pixels"]["positive"] > 0
                assert visible["polarity_pixels"]["negative"] > 0
                held_screenshots.append(
                    capture_replay_event_pixels(
                        screenshot,
                        context.root,
                        f"replay-held-{index}-{session.child.pid}",
                    )
                )
        drag.release()
    assert len(held_screenshots) == 2, held_screenshots
    assert held_screenshots[0]["mask_sha256"] != held_screenshots[1]["mask_sha256"]
    final_target = int(current["replay_scrub_target"])
    released = session.await_state(
        lambda state: (
            state.get("replay_scrubbing") == "false"
            and state.get("replay_request_pending") == "false"
            and state.get("replay_playing") == "false"
            and state.get("replay_cursor") == str(final_target)
            and state.get("painted_sensor_clock_us") == str(final_target)
        ),
        timeout=8,
    )
    assert released["painted_frame_digest"] == current["painted_frame_digest"]
    expected_final_target = round(start + (end - start) * continuous_moves[-1])
    assert final_target == expected_final_target, (
        final_target,
        expected_final_target,
        start,
        end,
    )
    paused_cursor = int(released["replay_cursor"])
    paused_fraction = (paused_cursor - start) / (end - start)
    with PointerDrag(
        context.helper,
        session.child.pid,
        *replay_track_point(released, paused_fraction, context.desktop_bounds),
    ) as drag:
        current = verify_replay_scrub_move(
            session, released, paused_fraction, stable_track, context.desktop_bounds
        )
        drag.move(*replay_track_point(current, 0.375, context.desktop_bounds))
        verify_replay_scrub_move(
            session, current, 0.375, stable_track, context.desktop_bounds
        )
        context.helper.request("key", pid=session.child.pid, key="escape")
        restored_paused = session.await_state(
            lambda state: (
                state.get("replay_scrubbing") == "false"
                and state.get("replay_request_pending") == "false"
                and state.get("replay_playing") == "false"
                and state.get("painted_sensor_clock_us") == state.get("replay_cursor")
            ),
            timeout=12,
        )
        tolerance = max(
            2, math.ceil((end - start) / float(released["replay_track_width"])) + 1
        )
        assert abs(int(restored_paused["replay_cursor"]) - paused_cursor) <= tolerance
        drag.release()
    _, play_controls = context.capture("scenario-replay-play-for-escape", owned)
    context.click("Play", play_controls, owned)
    playing = session.await_state(lambda state: state.get("replay_playing") == "true")
    playing_cursor = int(playing["replay_cursor"])
    playing_fraction = min(0.9, max(0.1, (playing_cursor - start) / (end - start)))
    with PointerDrag(
        context.helper,
        session.child.pid,
        *replay_track_point(playing, playing_fraction, context.desktop_bounds),
    ) as drag:
        current = playing
        for fraction in (0.25, 0.375):
            drag.move(*replay_track_point(current, fraction, context.desktop_bounds))
            current = verify_replay_scrub_move(
                session, current, fraction, stable_track, context.desktop_bounds
            )
        context.helper.request("key", pid=session.child.pid, key="escape")
        restored_playing = session.await_state(
            lambda state: (
                state.get("replay_scrubbing") == "false"
                and state.get("replay_request_pending") == "false"
                and state.get("replay_playing") == "true"
                and state.get("painted_sensor_clock_us") == state.get("replay_cursor")
            ),
            timeout=12,
        )
        tolerance = max(
            2, math.ceil((end - start) / float(playing["replay_track_width"])) + 1
        )
        assert abs(int(restored_playing["replay_cursor"]) - playing_cursor) <= tolerance
        drag.release()
    _, pause_controls = context.capture("scenario-replay-pause-after-escape", owned)
    context.click("Pause", pause_controls, owned)
    paused = session.await_state(lambda state: state.get("replay_playing") == "false")
    assert paused["replay_in"] in ("", str(final_target)), paused
    record_checkpoint(context, "replay-drag-final-target", released)
    return released, held_screenshots


def stop_replay(context, owned, source_hash=None, replay_source=None):
    _, controls = context.capture("scenario-replay-stop-entry", owned)
    context.click("Stop replay", controls, owned)
    stopped = context.session.await_state(
        lambda state: (
            state.get("phase") == "Completed"
            and state.get("replay_analysis_ready") == "false"
            and state.get("replay_request_pending") == "false"
            and state.get("replay_scrubbing") == "false"
        ),
        timeout=12,
    )
    assert not stopped["replay_analysis_generation"], stopped
    if source_hash is not None:
        assert replay_source is not None
        assert hashlib.sha256(replay_source.read_bytes()).hexdigest() == source_hash
    record_checkpoint(context, "replay-stopped", stopped)
    return stopped


def run_replay_drag_scenario(context):
    replay_source, fixture, source_hash = create_replay_fixture(
        context, "replay-drag-source"
    )
    replay, owned = open_replay_file(context, replay_source, "replay-drag")
    assert int(replay["replay_start"]) == fixture["start_sensor_time_us"], replay
    assert int(replay["replay_end"]) == fixture["end_sensor_time_us_inclusive"], replay
    assert hashlib.sha256(replay_source.read_bytes()).hexdigest() == source_hash
    for width, height in ((640, 480), (1024, 768), (1440, 900)):
        replay = context.resize_main(width, height)
        owned = context.place_owned(context.own_window())
        _, visible = context.capture(f"replay-layout-{width}x{height}", owned)
        manifest = {
            "schema_version": 1,
            "artifact": {
                "app_path": str(context.app),
                "main_sha256": context.main_sha256,
            },
            "checkpoints": [
                {
                    "id": "replay-controls",
                    "scenario": "Replay transport and clip selection at the supported viewport",
                    "image_path": visible["image_path"],
                    "image_sha256": visible["sha256"],
                    "theme": "system",
                    "viewport": {"width": width, "height": height},
                    "state": {"synthetic_only": True, "source": "Replay"},
                    "requirements": [
                        {
                            "id": "transport",
                            "type": "noul",
                            "expected": True,
                            "instructions": "Is a fully visible and readable Play or Pause control available in the replay transport?",
                        },
                        {
                            "id": "set-in",
                            "type": "noul",
                            "expected": True,
                            "instructions": "Is a fully visible and readable Set in control available for the replay selection?",
                        },
                        {
                            "id": "set-out",
                            "type": "noul",
                            "expected": True,
                            "instructions": "Is a fully visible and readable Set out control available for the replay selection?",
                        },
                    ],
                }
            ],
        }
        manifest_path = context.root / f"replay-layout-{width}x{height}-jev.json"
        receipt_path = context.root / f"replay-layout-{width}x{height}-jev-result.json"
        manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
        assert run_jev_judgment(str(manifest_path), str(receipt_path), 20) == 0, (
            receipt_path
        )
        judgment = json.loads(receipt_path.read_text(encoding="utf-8"))
        assert judgment["status"] == "pass", judgment
        for fraction in (1.0, 0.0):
            replay = seek_replay_fraction(
                context,
                replay,
                fraction,
                f"replay-{width}x{height}-endpoint-{fraction}",
            )
            expected = round(
                fixture["start_sensor_time_us"]
                + (
                    fixture["end_sensor_time_us_inclusive"]
                    - fixture["start_sensor_time_us"]
                )
                * fraction
            )
            assert int(replay["replay_cursor"]) == expected, (
                width,
                height,
                fraction,
                replay,
                expected,
            )
            record_checkpoint(
                context,
                f"replay-{width}x{height}-endpoint-{fraction}",
                replay,
            )
    replay = context.resize_main(1024, 768)
    owned = context.place_owned(context.own_window())
    released, held_screenshots = exercise_replay_drag(context, replay, owned)
    assert len(held_screenshots) == 2
    stopped = stop_replay(context, owned, source_hash, replay_source)
    print(
        "PASS focused bidirectional replay drag, frame correlation, exact release and paused/playing Escape:",
        released["replay_cursor"],
        stopped["replay_analysis_ready"],
        flush=True,
    )


def run_clipping_scenario(context):
    replay_source, fixture, source_hash = create_replay_fixture(
        context, "clipping-source"
    )
    replay, owned = open_replay_file(context, replay_source, "clipping")
    assert hashlib.sha256(replay_source.read_bytes()).hexdigest() == source_hash
    interval = fixture["end_sensor_time_us_inclusive"] - fixture["start_sensor_time_us"]
    start = fixture["start_sensor_time_us"] + round(interval * 0.125)
    end = fixture["start_sensor_time_us"] + round(interval * 0.25)
    selection_start = seek_replay_fraction(
        context,
        replay,
        (start - fixture["start_sensor_time_us"])
        / (fixture["end_sensor_time_us_inclusive"] - fixture["start_sensor_time_us"]),
        "clip-in",
    )
    assert int(selection_start["replay_cursor"]) == start
    _, in_controls = context.capture("scenario-clip-set-in", owned)
    context.click("Set in", in_controls, owned)
    selection_start = context.session.await_state(
        lambda state: (
            state.get("replay_in") == str(start)
            and state.get("replay_request_pending") == "false"
        )
    )
    selection_end = seek_replay_fraction(
        context,
        selection_start,
        (end - fixture["start_sensor_time_us"])
        / (fixture["end_sensor_time_us_inclusive"] - fixture["start_sensor_time_us"]),
        "clip-out",
    )
    assert int(selection_end["replay_cursor"]) == end
    _, out_controls = context.capture("scenario-clip-set-out", owned)
    context.click("Set out", out_controls, owned)
    selection = context.session.await_state(
        lambda state: (
            state.get("replay_in") == str(start)
            and state.get("replay_out") == str(end)
            and state.get("replay_request_pending") == "false"
        )
    )
    assert int(selection["replay_out"]) > int(selection["replay_in"])
    record_checkpoint(context, "clip-selection-established", selection)
    _, inspector_controls = context.capture("scenario-clip-inspector-entry", owned)
    visible_controls = {item["text"].lower() for item in inspector_controls["controls"]}
    if "fewer tools" in visible_controls:
        context.click("Fewer tools", inspector_controls, owned)
        _, inspector_controls = context.capture(
            "scenario-clip-inspector-collapsed", owned
        )
    assert any(
        item["text"].lower() == "more tools" for item in inspector_controls["controls"]
    ), inspector_controls["controls"]
    context.click("More tools", inspector_controls, owned)
    _, inspector_controls = context.capture("scenario-clip-inspector-open", owned)
    assert any(
        item["text"].lower() == "fewer tools" for item in inspector_controls["controls"]
    ), inspector_controls["controls"]
    context.click("Original Events", inspector_controls, owned)
    _, export_controls = context.capture("scenario-clip-original-events", owned)
    assert any(
        item["text"].lower() == "export clip" for item in export_controls["controls"]
    ), export_controls["controls"]
    output_files_before = set(context.destination.glob("clipping-source-clip-*.mcap"))
    context.click("Export clip", export_controls, owned)

    def clip_export_finished(state):
        new_outputs = (
            set(context.destination.glob("clipping-source-clip-*.mcap"))
            - output_files_before
        )
        return len(new_outputs) == 1 and state.get("replay_request_pending") == "false"

    export_state = context.session.await_state(clip_export_finished, timeout=20)
    clip_outputs = sorted(
        set(context.destination.glob("clipping-source-clip-*.mcap"))
        - output_files_before
    )
    assert len(clip_outputs) == 1, clip_outputs
    clip_output = clip_outputs[0].resolve(strict=True)
    assert clip_output.parent == context.destination.resolve(strict=True), clip_output
    export_receipt, export_screen = context.capture(
        "scenario-clip-export-complete", owned
    )
    export_text = text_from_evidence(export_screen)
    assert "exported original events" in export_text.lower(), export_text
    resources = context.app / "Contents/Resources"
    clip_readback = json.loads(
        run(
            str(resources / "python/bin/python3"),
            "-I",
            "-B",
            "-c",
            CLIP_READBACK,
            str(resources),
            str(replay_source),
            str(clip_output),
            source_hash,
            str(start),
            str(end),
        )
    )
    assert clip_readback["source_unchanged"] is True, clip_readback
    assert clip_readback["crc_validated"] is True, clip_readback
    assert clip_readback["source_sha256"] == source_hash, clip_readback
    assert hashlib.sha256(replay_source.read_bytes()).hexdigest() == source_hash
    record_checkpoint(
        context,
        "clip-export-readback",
        export_state,
        {
            "kind": "mcap-clip-export",
            "source_path": str(replay_source),
            "source_sha256": source_hash,
            "clip_path": str(clip_output),
            "clip_sha256": clip_readback["output_sha256"],
            "events": clip_readback["events"],
            "triggers": clip_readback["triggers"],
            "start_sensor_time_us": clip_readback["start_sensor_time_us"],
            "end_sensor_time_us_exclusive": clip_readback[
                "end_sensor_time_us_exclusive"
            ],
        },
    )
    stopped = stop_replay(context, owned, source_hash, replay_source)
    print(
        "PASS focused selection export, event/trigger interval and CRC readback:",
        export_receipt,
        clip_readback,
        stopped["phase"],
        flush=True,
    )


def run_diagnostics_scenario(context):
    replay_source, fixture, source_hash = create_replay_fixture(
        context, "diagnostics-valid-source"
    )
    corrupt_source = context.root / "diagnostics-corrupt-source.mcap"
    original = replay_source.read_bytes()
    assert len(original) > 32
    corrupt_source.write_bytes(original[:-1])
    assert corrupt_source.read_bytes() != original
    context.active_artifact = {
        "kind": "corrupt-mcap-input",
        "path": str(corrupt_source),
        "valid_source_path": str(replay_source),
        "valid_source_sha256": source_hash,
    }
    context.resize_main(1100, 800)
    owned = context.place_owned(context.own_window())
    _, picker = context.capture("scenario-diagnostics-corrupt-picker", owned)
    context.click("Open recording for replay...", picker, owned)
    run("/usr/bin/osascript", "-e", PICK_REPLAY_FILE, str(corrupt_source))
    failed = context.session.await_state(
        lambda state: state.get("source") == "Replay" and state.get("phase") == "Error",
        timeout=20,
    )
    failed_window = context.place_owned(context.own_window())
    _, failure = context.capture("scenario-diagnostics-replay-error", failed_window)
    failure_text = text_from_evidence(failure)
    assert "Replay failed" in failure_text, failure_text
    assert "Open recording for replay" in failure_text, failure_text
    record_checkpoint(context, "software-error-observed", failed)
    context.active_artifact = {
        "kind": "mcap-recovery-input",
        "path": str(replay_source),
        "sha256": source_hash,
    }
    context.click("Open recording for replay", failure, failed_window)
    run("/usr/bin/osascript", "-e", PICK_REPLAY_FILE, str(replay_source))
    recovered = context.session.await_state(
        lambda state: (
            state.get("source") == "Replay"
            and state.get("phase") == "Running"
            and state.get("replay_analysis_ready") == "true"
            and int(state.get("replay_analysis_generation", 0)) > 0
            and int(state.get("frame", 0)) > 0
            and state.get("painted_frame_digest")
        ),
        timeout=20,
    )
    assert hashlib.sha256(replay_source.read_bytes()).hexdigest() == source_hash
    record_checkpoint(context, "software-error-recovered", recovered)
    stopped = stop_replay(context, context.place_owned(context.own_window()))
    print(
        "PASS real corrupt-MCAP software error and valid-MCAP recovery:",
        failed["phase_label"],
        recovered["replay_analysis_ready"],
        fixture["events"],
        stopped["phase"],
        flush=True,
    )


def run_focused_scenario(name, context):
    try:
        runner = SCENARIO_RUNNERS[name]
    except KeyError:
        raise ValueError(f"No focused UI scenario runner for {name}") from None
    return runner(context)


SCENARIO_RUNNERS = {
    "layout": run_layout_scenario,
    "diagnostics": run_diagnostics_scenario,
    "telemetry": run_telemetry_scenario,
    "recording": run_recording_scenario,
    "replay-drag": run_replay_drag_scenario,
    "clipping": run_clipping_scenario,
    "settings": run_settings_scenario,
}


def aerospace_cli_from_inventory(inventory):
    candidates = {
        path.resolve()
        for line in inventory.splitlines()
        for path in [pathlib.Path(line)]
        if path.name == "aerospace"
        and path.parent.name == "bin"
        and path.is_file()
        and path.stat().st_mode & 0o111
    }
    if len(candidates) > 1:
        raise RuntimeError("Homebrew reports multiple AeroSpace executables")
    return str(next(iter(candidates))) if candidates else None


def installed_aerospace_cli():
    executable = shutil.which("aerospace")
    if executable:
        return executable
    homebrew_bin = pathlib.Path("/opt/homebrew/bin")
    executable = homebrew_bin / "aerospace"
    if executable.is_file():
        return str(executable)
    homebrew = pathlib.Path(shutil.which("brew") or homebrew_bin / "brew")
    if not homebrew.is_file():
        return None
    try:
        inventory = run(str(homebrew), "list", "--cask", "aerospace")
    except RuntimeError:
        return None
    return aerospace_cli_from_inventory(inventory)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--app",
        type=pathlib.Path,
        default=ROOT / "result/Applications/Prophesee Capture.app",
    )
    parser.add_argument(
        "--scenario",
        choices=(
            "all",
            "layout",
            "diagnostics",
            "telemetry",
            "recording",
            "replay-drag",
            "clipping",
            "settings",
            "preflight",
        ),
        default="all",
    )
    args = parser.parse_args()
    selected_plan = scenario_plan(args.scenario)
    SCRATCH.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(
        prefix="prophesee-visible-", dir=SCRATCH, delete=False
    ) as temporary:
        root = pathlib.Path(temporary)
        print("Evidence directory:", root, flush=True)
        app = args.app.resolve(strict=True)
        require_managed_manifest(app)
        main_sha256 = hashlib.sha256(
            (app / "Contents/MacOS/prophesee-gpui").read_bytes()
        ).hexdigest()
        print("Testing staged bundle:", app, flush=True)
        print("Executable SHA-256:", main_sha256, flush=True)
        home = root / "home"
        home.mkdir()
        helper = NativeUIHelper(root, home)
        helper.start()
        install_native_helper(helper)
        helper.timings["scenario"] = args.scenario
        try:
            preflight = helper.preflight()
            if args.scenario == "preflight":
                receipt = {
                    "status": "ready",
                    "artifact": {"app_path": str(app), "main_sha256": main_sha256},
                    "preflight": preflight,
                    "timings": helper.timings,
                    "evidence_directory": str(root),
                }
                print("PREFLIGHT " + json.dumps(receipt, sort_keys=True), flush=True)
                (root / "ui-test-timings.json").write_text(
                    json.dumps(receipt, indent=2, sort_keys=True) + "\n"
                )
                helper.close()
                install_native_helper(None)
                return 0
        except NativeHelperBlocked as error:
            blocked = {
                "status": "blocked",
                "artifact": {"app_path": str(app), "main_sha256": main_sha256},
                "scenario": args.scenario,
                "blockers": error.result.get("blockers", []),
                "timings": helper.timings,
                "evidence_directory": str(root),
            }
            print("BLOCKED " + json.dumps(blocked, sort_keys=True), flush=True)
            (root / "ui-test-timings.json").write_text(
                json.dumps(blocked, indent=2, sort_keys=True) + "\n"
            )
            helper.close()
            install_native_helper(None)
            return 2
        except BaseException:
            helper.close()
            install_native_helper(None)
            raise
        run("/usr/bin/codesign", "--verify", "--deep", "--strict", str(app))
        session_started = time.perf_counter()
        session = Session(app, root, home)
        helper.timings["app_startup_seconds"] = time.perf_counter() - session_started
        original = dark_mode()
        destination = root / "recordings"
        destination.mkdir()
        checkpoints = []
        checkpoint_context = SimpleNamespace(
            session=session,
            checkpoints=checkpoints,
            active_artifact={
                "kind": "application",
                "path": str(app),
                "main_sha256": main_sha256,
            },
        )
        desktop_bounds = tuple(
            float(value)
            for value in run(
                "/usr/bin/osascript",
                "-e",
                'tell application "Finder" to get bounds of window of desktop',
            ).split(",")
        )

        def own_window():
            return await_window(session.child.pid, timeout=5)

        floating_windows = set()
        aerospace = installed_aerospace_cli()

        def float_owned(window):
            assert window["kCGWindowOwnerPID"] == session.child.pid, window
            window_id = window["kCGWindowNumber"]
            if aerospace is not None and window_id not in floating_windows:
                run(aerospace, "layout", "--window-id", str(window_id), "floating")
                floating_windows.add(window_id)

        def resize_main(width, height):
            state = session.command("status")
            window = own_window()
            float_owned(window)
            bounds = window["kCGWindowBounds"]
            chrome_width = float(bounds["Width"]) - float(state["viewport_width"])
            chrome_height = float(bounds["Height"]) - float(state["viewport_height"])
            assert 0 <= chrome_width <= 100 and 0 <= chrome_height <= 100, (
                bounds,
                state,
            )
            helper.request(
                "resize",
                pid=session.child.pid,
                width=width + chrome_width,
                height=height + chrome_height,
                title=window.get("kCGWindowName", "Prophesee Capture"),
            )
            return session.await_state(
                lambda current: (
                    current.get("viewport_width") == str(width)
                    and current.get("viewport_height") == str(height)
                )
            )

        def prepare_click(label, evidence, target=None):
            helper = native_helper()
            assert helper is not None, "Persistent native helper is unavailable"
            helper.request("activate", pid=session.child.pid)
            target_window = target or own_window()
            assert target_window["kCGWindowNumber"] == evidence["window_id"], (
                "Control evidence belongs to a different window frame",
                label,
                target_window,
                evidence.get("window"),
            )
            observation = locate_control(
                pathlib.Path(evidence["image_path"]),
                evidence["sha256"],
                label,
                {"app_path": str(app), "main_sha256": main_sha256},
                pathlib.Path(evidence["image_path"]).with_suffix(".jev-target.json"),
            )
            print("JEV CONTROL " + json.dumps(observation, sort_keys=True), flush=True)
            return {
                "pid": session.child.pid,
                "window_id": evidence["window_id"],
                "label": label,
                "image_path": evidence["image_path"],
                "image_sha256": evidence["sha256"],
                "image_width": evidence["width"],
                "image_height": evidence["height"],
                "window_bounds": evidence["window_bounds"],
                "observed_label": label,
                "line": label,
                "bounds": observation["bounds"],
                "confidence": observation["confidence"],
                "model": observation["model"],
                "presence_probability": observation["presence_probability"],
            }

        def click(label, evidence, target=None):
            arguments = prepare_click(label, evidence, target)
            return helper.request("activate_jev_control", **arguments)

        def place_owned(window, title=None):
            float_owned(window)
            title = title or window.get("kCGWindowName", "Prophesee Capture")
            bounds = window["kCGWindowBounds"]
            helper.request(
                "resize",
                pid=session.child.pid,
                width=bounds["Width"],
                height=bounds["Height"],
                title=title,
            )
            placed = next(
                item
                for item in windows()
                if item["kCGWindowNumber"] == window["kCGWindowNumber"]
            )
            bounds = placed["kCGWindowBounds"]
            assert (
                desktop_bounds[0] <= bounds["X"]
                and desktop_bounds[1] <= bounds["Y"]
                and bounds["X"] + bounds["Width"] <= desktop_bounds[2]
                and bounds["Y"] + bounds["Height"] <= desktop_bounds[3]
            ), ("Test window is not wholly on screen", bounds, desktop_bounds)
            return placed

        if selected_plan != ("all",):
            checkpoints = []
            context = SimpleNamespace(
                app=app,
                main_sha256=main_sha256,
                root=root,
                home=home,
                helper=helper,
                session=session,
                destination=destination,
                desktop_bounds=desktop_bounds,
                checkpoints=checkpoint_context.checkpoints,
                active_artifact=checkpoint_context.active_artifact,
                own_window=own_window,
                resize_main=resize_main,
                click=click,
                prepare_click=prepare_click,
                place_owned=place_owned,
                capture=lambda label, target=None: capture(
                    (target or own_window())["kCGWindowNumber"],
                    label,
                    recognize_text=args.scenario != "replay-drag",
                ),
            )
            scenario_started = time.perf_counter()
            scenario_status = "running"
            try:
                for scenario_name in selected_plan:
                    run_focused_scenario(scenario_name, context)
                scenario_status = "passed"
                run("/usr/bin/codesign", "--verify", "--deep", "--strict", str(app))
            except Exception:
                scenario_status = "failed"
                raise
            finally:
                try:
                    dark_mode(original)
                    assert dark_mode() == original
                finally:
                    session.cleanup()
                    helper.timings["scenario_seconds"] = (
                        time.perf_counter() - scenario_started
                    )
                    receipt = {
                        "status": scenario_status,
                        "artifact": {"app_path": str(app), "main_sha256": main_sha256},
                        "scenario": args.scenario,
                        "evidence_directory": str(root),
                        "test_child_reaped": session.child.poll() is not None,
                        "checkpoints": checkpoints,
                        "timings": helper.timings,
                    }
                    (root / "ui-test-timings.json").write_text(
                        json.dumps(receipt, indent=2, sort_keys=True) + "\n"
                    )
                    print(
                        "UI SCENARIO " + json.dumps(receipt, sort_keys=True), flush=True
                    )
                    helper.close()
                    install_native_helper(None)
            return 0

        scenario_started = time.perf_counter()
        scenario_status = "running"
        try:
            session.command("settings_output", str(destination))
            session.command("settings_accumulation", "20")
            session.command("close_settings")
            helper.request("activate", pid=session.child.pid)
            owned = own_window()
            float_owned(owned)
            resize_main(640, 480)
            minimum = session.await_state(
                lambda s: (
                    s.get("viewport_width") == "640"
                    and s.get("viewport_height") == "480"
                )
            )
            owned = place_owned(own_window())
            bounds = owned["kCGWindowBounds"]
            assert bounds["Width"] > 0 and bounds["Height"] > 0, bounds
            print(
                "Observed GPUI layout viewport:",
                minimum["viewport_width"],
                minimum["viewport_height"],
                flush=True,
            )
            print("Observed window bounds:", owned["kCGWindowBounds"], flush=True)
            for value, label, background, surface in (
                (False, "final-light", "f1f3f6", "ffffff"),
                (True, "final-dark", "15171b", "202329"),
            ):
                dark_mode(value)
                assert dark_mode() == value, "macOS appearance did not change"
                path, evidence = capture(owned["kCGWindowNumber"], label)
                assert_palette_colors(evidence, background, surface)
                for text in (
                    "Camera",
                    "Synthetic demo",
                    "Start camera preview",
                    "Event preview",
                    "Camera controls",
                ):
                    assert any(
                        text.lower() in item["text"].lower()
                        for item in evidence["text"]
                    ), text
                print(
                    "PASS preview-first visible controls and live system palette:",
                    label,
                    path,
                    flush=True,
                )
            assert session.command("status")["phase"] == "Idle", (
                "The software verifier must never start camera capture"
            )
            click("Synthetic demo", evidence)
            session.await_state(
                lambda state: state.get("selected_source") == "Synthetic demo"
            )
            assert session.command("status")["phase"] == "Idle", (
                "Selecting a source must not start capture"
            )
            _, selected = capture(owned["kCGWindowNumber"], "hig-source-selected")
            assert any(
                "Start synthetic preview" in item["text"] for item in selected["text"]
            ), selected["text"]
            click("Start synthetic preview", selected)
            live = session.await_state(
                lambda s: s.get("phase") == "Running" and int(s.get("total", 0)) > 0
            )
            session.advance_synthetic(4)
            assert not list(destination.iterdir()), "Preview created a recording"
            print(
                "PASS actual source selection and primary Start button:",
                live["total"],
                "events",
                flush=True,
            )
            path, preview = capture(owned["kCGWindowNumber"], "final-visible-events")
            assert any("Event preview" in item["text"] for item in preview["text"]), (
                preview["text"]
            )
            pixels = preview["polarity_pixels"]
            assert pixels["positive"] > 0 and pixels["negative"] > 0, pixels
            print(
                "PASS screenshot polarity pixels without scrolling:",
                path,
                pixels,
                flush=True,
            )
            click("Pause preview", preview)
            frozen = session.await_state(lambda s: s.get("paused") == "true")
            session.advance_synthetic()
            paused = session.command("status")
            assert paused["paint_sequence"] == frozen["paint_sequence"], (
                frozen,
                paused,
            )
            assert int(paused["total"]) > int(frozen["total"]), (frozen, paused)
            _, paused_controls = capture(owned["kCGWindowNumber"], "hig-paused")
            click("Resume preview", paused_controls)
            session.await_state(lambda state: state.get("paused") == "false")
            session.advance_synthetic()
            session.await_state(
                lambda s: (
                    s.get("paused") == "false"
                    and int(s["paint_sequence"]) > int(paused["paint_sequence"])
                )
            )
            print(
                "PASS actual Pause/Resume controls while acquisition continues",
                flush=True,
            )
            resize_main(1100, 800)
            session.await_state(
                lambda s: (
                    s.get("viewport_width") == "1100"
                    and s.get("viewport_height") == "800"
                )
            )
            owned = place_owned(own_window())
            bounds = owned["kCGWindowBounds"]
            assert bounds["Width"] > 0 and bounds["Height"] > 0, bounds
            path, wide = capture(owned["kCGWindowNumber"], "hig-wide")
            assert any("Setup" in item["text"] for item in wide["text"]), wide["text"]
            assert any("Event preview" in item["text"] for item in wide["text"]), wide[
                "text"
            ]
            assert (
                wide["polarity_pixels"]["positive"] > 0
                and wide["polarity_pixels"]["negative"] > 0
            )
            print("PASS wide sidebar and live event image:", bounds, path, flush=True)
            click("Start recording", wide)
            active = session.await_state(
                lambda state: state.get("recording_phase") == "Some(Recording)"
            )
            recording = pathlib.Path(active["recording"])
            session.advance_synthetic(3)
            _, recording_controls = capture(
                owned["kCGWindowNumber"], "visible-recording-active"
            )
            click("Stop recording", recording_controls)
            saved = session.await_state(
                lambda state: (
                    state.get("recording_phase") == "Some(Completed)"
                    and state.get("recording_finalized") == "true"
                )
            )
            assert len(rows(recording)) == int(saved["recorded_events"]) > 0
            assert recording.stat().st_size == int(saved["bytes"])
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
            session.advance_synthetic()
            after_recording = session.command("status")
            assert after_recording["phase"] == "Running"
            assert int(after_recording["total"]) > int(saved["total"])
            print("PASS actual independent recording controls:", readback, flush=True)
            resize_main(640, 480)
            owned = place_owned(own_window())
            bounds = owned["kCGWindowBounds"]
            helper.request(
                "scroll",
                pid=session.child.pid,
                x=bounds["X"] + bounds["Width"] * 0.75,
                y=bounds["Y"] + bounds["Height"] * 0.65,
                lines=-35,
            )
            path, setup = capture(owned["kCGWindowNumber"], "hig-minimum-setup")
            for text in (
                "Setup",
                "DEVICE",
                "DESTINATION",
                "Open recording for replay",
                "Stop preview",
            ):
                assert any(
                    text.lower() in item["text"].lower() for item in setup["text"]
                ), (text, setup["text"])
            print(
                "PASS minimum-size Setup scroll with persistent Stop control:",
                bounds,
                path,
                flush=True,
            )
            _, controls = capture(owned["kCGWindowNumber"], "final-controls-running")
            click("Stop preview", controls)
            terminal = session.await_state(lambda s: s.get("phase") == "Completed")
            assert recording.stat().st_size == int(terminal["bytes"])
            print(
                "PASS actual visible Stop button:",
                saved["recorded_events"],
                "saved events",
                flush=True,
            )

            session.command("open_settings")
            settings_window = await_window(
                session.child.pid,
                title="Settings",
                excluding=[owned["kCGWindowNumber"]],
                timeout=8,
            )
            session.command("resize_settings", "520x580")
            settings_window = next(
                w
                for w in windows()
                if w["kCGWindowNumber"] == settings_window["kCGWindowNumber"]
            )
            settings_window = place_owned(settings_window, "Settings")
            path, settings = capture(settings_window["kCGWindowNumber"], "hig-settings")
            for text in (
                "Recording",
                "Preview",
                "20 ms",
                "50 ms",
                "100 ms",
                "Fit preview to window",
            ):
                assert any(
                    text.lower() in item["text"].lower() for item in settings["text"]
                ), (text, settings["text"])
            click("100 ms", settings, settings_window)
            session.await_state(lambda s: s.get("accumulation") == "100")
            click("Fit preview to window", settings, settings_window)
            session.await_state(lambda s: s.get("fit") == "false")
            print(
                "PASS grouped Settings and actual accumulation/Fit clicks:",
                path,
                flush=True,
            )
            session.command("close_settings")
            helper.request("activate", pid=session.child.pid)
            _, controls_entry = capture(
                owned["kCGWindowNumber"], "camera-controls-entry"
            )
            existing_window_ids = {
                item["kCGWindowNumber"]
                for item in windows()
                if item.get("kCGWindowOwnerPID") == session.child.pid
            }
            click("Camera controls", controls_entry, owned)

            device_window = await_window(
                session.child.pid,
                title="Camera controls",
                excluding=existing_window_ids,
                timeout=8,
            )
            device_window = place_owned(device_window, "Camera controls")
            helper.request("key", pid=session.child.pid, key="tab")
            helper.request("key", pid=session.child.pid, key="space")
            path, expanded = capture(
                device_window["kCGWindowNumber"], "camera-controls-keyboard-expanded"
            )
            assert any(
                "Hide advanced bias registers" in item["text"]
                for item in expanded["text"]
            ), expanded["text"]
            click("Hide advanced bias registers", expanded, device_window)
            _, collapsed = capture(
                device_window["kCGWindowNumber"], "camera-controls-pointer-collapsed"
            )
            assert any(
                "Show advanced bias registers" in item["text"]
                for item in collapsed["text"]
            ), collapsed["text"]
            helper.request(
                "resize",
                pid=session.child.pid,
                width=640,
                height=720,
                title="Camera controls",
            )
            device_window = next(
                item
                for item in windows()
                if item["kCGWindowNumber"] == device_window["kCGWindowNumber"]
            )
            device_window = place_owned(device_window, "Camera controls")
            bounds = device_window["kCGWindowBounds"]
            helper.request(
                "scroll",
                pid=session.child.pid,
                x=bounds["X"] + bounds["Width"] / 2,
                y=bounds["Y"] + bounds["Height"] / 2,
                lines=60,
            )
            path, narrow_controls = capture(
                device_window["kCGWindowNumber"], "camera-controls-narrow"
            )
            assert bounds["Width"] == 640, bounds
            for label in ("Camera controls", "ON/OFF thresholds"):
                assert any(label in item["text"] for item in narrow_controls["text"]), (
                    label,
                    narrow_controls["text"],
                )
            print(
                "PASS actual Camera controls entry, keyboard/pointer disclosure and narrow layout:",
                path,
                flush=True,
            )
            helper.request("key", pid=session.child.pid, key="w", command=True)
            session.await_state(
                lambda _: (
                    not any(
                        item["kCGWindowNumber"] == device_window["kCGWindowNumber"]
                        for item in windows()
                    )
                ),
                timeout=5,
            )
            resize_main(1100, 800)
            session.await_state(
                lambda state: (
                    state.get("viewport_width") == "1100"
                    and state.get("viewport_height") == "800"
                )
            )
            owned = place_owned(own_window())
            resources = app / "Contents/Resources"
            replay_source = root / "replay-source.mcap"
            fixture = json.loads(
                run(
                    str(resources / "python/bin/python3"),
                    "-I",
                    "-B",
                    "-c",
                    REPLAY_FIXTURE,
                    str(resources),
                    str(replay_source),
                )
            )
            assert fixture["events"] == 216 and fixture["triggers"] == 14, fixture
            assert (
                fixture["end_sensor_time_us_inclusive"]
                - fixture["start_sensor_time_us"]
                >= 300_000
            ), fixture
            source_hash = fixture["source_sha256"]
            assert hashlib.sha256(replay_source.read_bytes()).hexdigest() == source_hash
            output_files_before = set(destination.glob("replay-source-clip-*.mcap"))
            _, replay_picker = capture(owned["kCGWindowNumber"], "replay-picker-entry")
            click("Open recording for replay", replay_picker, owned)
            run(
                "/usr/bin/osascript",
                "-e",
                PICK_REPLAY_FILE,
                str(replay_source),
            )
            replay = session.await_state(
                lambda state: (
                    state.get("source") == "Replay"
                    and state.get("phase") == "Running"
                    and state.get("replay_analysis_ready") == "true"
                    and int(state.get("replay_analysis_generation", 0)) > 0
                    and int(state.get("frame", 0)) > 0
                    and state.get("frame") == state.get("paint_sequence")
                    and state.get("painted_frame_digest")
                    and state.get("painted_sensor_clock_us")
                    and state.get("replay_cursor")
                    and state.get("replay_track_width")
                ),
                timeout=20,
            )
            replay_generation = int(replay["replay_analysis_generation"])
            assert int(replay["replay_start"]) == fixture["start_sensor_time_us"], (
                replay
            )
            assert (
                int(replay["replay_end"]) == fixture["end_sensor_time_us_inclusive"]
            ), replay
            assert hashlib.sha256(replay_source.read_bytes()).hexdigest() == source_hash
            _, replay_controls = capture(
                owned["kCGWindowNumber"], "replay-analysis-ready"
            )
            assert any(
                item["text"].lower() in {"play", "pause"}
                for item in replay_controls["controls"]
            ), replay_controls["controls"]
            if replay["replay_playing"] == "true":
                click("Pause", replay_controls, owned)
                replay = session.await_state(
                    lambda state: state.get("replay_playing") == "false"
                )
            else:
                click("Play", replay_controls, owned)
                session.await_state(lambda state: state.get("replay_playing") == "true")
                _, playing_controls = capture(
                    owned["kCGWindowNumber"], "replay-playing"
                )
                click("Pause", playing_controls, owned)
                replay = session.await_state(
                    lambda state: state.get("replay_playing") == "false"
                )
            assert replay["replay_playing"] == "false", replay
            stable_track = replay_track_signature(replay)
            held_screenshots = []
            continuous_moves = (
                0.25,
                0.375,
                0.5,
                0.625,
                0.75,
                0.875,
                0.75,
                0.625,
                0.5,
                0.375,
                0.25,
                0.125,
            )
            increasing = sum(
                right > left
                for left, right in zip((0.125, *continuous_moves), continuous_moves)
            )
            decreasing = sum(
                right < left
                for left, right in zip((0.125, *continuous_moves), continuous_moves)
            )
            assert increasing >= 3 and decreasing >= 3
            with PointerDrag(
                native_helper(),
                session.child.pid,
                *replay_track_point(replay, 0.125, desktop_bounds),
            ) as drag:
                current = verify_replay_scrub_move(
                    session, replay, 0.125, stable_track, desktop_bounds
                )
                for index, fraction in enumerate(continuous_moves):
                    drag.move(*replay_track_point(current, fraction, desktop_bounds))
                    current = verify_replay_scrub_move(
                        session, current, fraction, stable_track, desktop_bounds
                    )
                    if index in (1, 7):
                        screenshot, visible = capture(
                            owned["kCGWindowNumber"],
                            f"replay-held-{index}-{session.child.pid}",
                        )
                        assert (
                            visible["polarity_pixels"]["positive"] > 0
                            and visible["polarity_pixels"]["negative"] > 0
                        ), visible["polarity_pixels"]
                        held_screenshots.append(
                            capture_replay_event_pixels(
                                screenshot,
                                root,
                                f"replay-held-{index}-{session.child.pid}",
                            )
                        )
                drag.release()
            assert len(held_screenshots) == 2, held_screenshots
            assert (
                held_screenshots[0]["mask_sha256"] != held_screenshots[1]["mask_sha256"]
            ), held_screenshots
            final_drag_target = int(current["replay_scrub_target"])
            released = session.await_state(
                lambda state: (
                    state.get("replay_scrubbing") == "false"
                    and state.get("replay_request_pending") == "false"
                    and state.get("replay_playing") == "false"
                    and state.get("replay_cursor") == str(final_drag_target)
                    and state.get("painted_sensor_clock_us") == str(final_drag_target)
                ),
                timeout=8,
            )
            assert released["painted_frame_digest"] == current["painted_frame_digest"]
            assert final_drag_target == fixture["start_sensor_time_us"] + 50_000
            _, in_controls = capture(owned["kCGWindowNumber"], "replay-set-in-entry")
            click("Set in", in_controls, owned)
            in_state = session.await_state(
                lambda state: (
                    state.get("replay_in") == str(final_drag_target)
                    and state.get("replay_request_pending") == "false"
                )
            )
            assert int(in_state["replay_in"]) == final_drag_target, in_state
            _, play_controls = capture(
                owned["kCGWindowNumber"], "replay-play-before-cancel"
            )
            click("Play", play_controls, owned)
            playing = session.await_state(
                lambda state: state.get("replay_playing") == "true"
            )
            escape_start_cursor = int(playing["replay_cursor"])
            escape_start_fraction = (
                escape_start_cursor - int(playing["replay_start"])
            ) / (int(playing["replay_end"]) - int(playing["replay_start"]))
            escape_start_fraction = min(0.9, max(0.1, escape_start_fraction))
            with PointerDrag(
                native_helper(),
                session.child.pid,
                *replay_track_point(playing, escape_start_fraction, desktop_bounds),
            ) as drag:
                current = playing
                for fraction in (0.25, 0.375):
                    drag.move(*replay_track_point(current, fraction, desktop_bounds))
                    current = verify_replay_scrub_move(
                        session, current, fraction, stable_track, desktop_bounds
                    )
                helper.request("key", pid=session.child.pid, key="escape")
                restored_playback = session.await_state(
                    lambda state: (
                        state.get("replay_scrubbing") == "false"
                        and state.get("replay_request_pending") == "false"
                        and state.get("replay_playing") == "true"
                        and state.get("painted_sensor_clock_us")
                        == state.get("replay_cursor")
                    ),
                    timeout=12,
                )
                cursor_tolerance = max(
                    2,
                    math.ceil(
                        (int(playing["replay_end"]) - int(playing["replay_start"]))
                        / float(playing["replay_track_width"])
                    )
                    + 1,
                )
                assert abs(
                    int(restored_playback["replay_cursor"]) - escape_start_cursor
                ) <= (cursor_tolerance), (escape_start_cursor, restored_playback)
                drag.release()
            _, pause_controls = capture(
                owned["kCGWindowNumber"], "replay-pause-after-cancel"
            )
            click("Pause", pause_controls, owned)
            replay = session.await_state(
                lambda state: state.get("replay_playing") == "false"
            )
            assert replay["replay_in"] == str(final_drag_target), replay
            with PointerDrag(
                native_helper(),
                session.child.pid,
                *replay_track_point(replay, 0.125, desktop_bounds),
            ) as drag:
                current = replay
                for fraction in (0.25, 0.375, 0.5, 0.625, 0.75):
                    drag.move(*replay_track_point(current, fraction, desktop_bounds))
                    current = verify_replay_scrub_move(
                        session, current, fraction, stable_track, desktop_bounds
                    )
                drag.release()
            selected_end = fixture["start_sensor_time_us"] + 300_000
            selected_out_cursor = session.await_state(
                lambda state: (
                    state.get("replay_scrubbing") == "false"
                    and state.get("replay_request_pending") == "false"
                    and state.get("replay_playing") == "false"
                    and state.get("replay_cursor") == str(selected_end)
                    and state.get("painted_sensor_clock_us") == str(selected_end)
                ),
                timeout=8,
            )
            _, out_controls = capture(owned["kCGWindowNumber"], "replay-set-out-entry")
            click("Set out", out_controls, owned)
            selection = session.await_state(
                lambda state: (
                    state.get("replay_in") == str(final_drag_target)
                    and state.get("replay_out") == str(selected_end)
                    and state.get("replay_request_pending") == "false"
                )
            )
            assert int(selection["replay_out"]) > int(selection["replay_in"])
            _, inspector_controls = capture(
                owned["kCGWindowNumber"], "replay-inspector-entry"
            )
            visible_controls = {
                item["text"].lower() for item in inspector_controls["controls"]
            }
            if "fewer tools" in visible_controls:
                click("Fewer tools", inspector_controls, owned)
                _, inspector_controls = capture(
                    owned["kCGWindowNumber"], "replay-inspector-collapsed"
                )
            assert any(
                item["text"].lower() == "more tools"
                for item in inspector_controls["controls"]
            ), inspector_controls["controls"]
            click("More tools", inspector_controls, owned)
            _, inspector_controls = capture(
                owned["kCGWindowNumber"], "replay-inspector-open"
            )
            assert any(
                item["text"].lower() == "fewer tools"
                for item in inspector_controls["controls"]
            ), inspector_controls["controls"]
            click("Original Events", inspector_controls, owned)
            _, export_controls = capture(
                owned["kCGWindowNumber"], "replay-original-events-selected"
            )
            assert any(
                item["text"].lower() == "export clip"
                for item in export_controls["controls"]
            ), export_controls["controls"]
            click("Export clip", export_controls, owned)

            def clip_export_finished(state):
                new_outputs = set(destination.glob("replay-source-clip-*.mcap")) - (
                    output_files_before
                )
                return (
                    len(new_outputs) == 1
                    and state.get("replay_request_pending") == "false"
                )

            export_state = session.await_state(clip_export_finished, timeout=20)
            clip_outputs = sorted(
                set(destination.glob("replay-source-clip-*.mcap")) - output_files_before
            )
            assert len(clip_outputs) == 1, clip_outputs
            clip_output = clip_outputs[0].resolve(strict=True)
            assert clip_output.parent == destination.resolve(strict=True), clip_output
            export_receipt, export_screen = capture(
                owned["kCGWindowNumber"], "replay-export-complete"
            )
            export_text = " ".join(item["text"] for item in export_screen["text"])
            assert "exported original events" in export_text.lower(), export_text
            clip_readback = json.loads(
                run(
                    str(resources / "python/bin/python3"),
                    "-I",
                    "-B",
                    "-c",
                    CLIP_READBACK,
                    str(resources),
                    str(replay_source),
                    str(clip_output),
                    source_hash,
                    str(final_drag_target),
                    str(selected_end),
                )
            )
            assert clip_readback["source_unchanged"] is True, clip_readback
            assert clip_readback["crc_validated"] is True, clip_readback
            assert clip_readback["source_sha256"] == source_hash, clip_readback
            assert hashlib.sha256(replay_source.read_bytes()).hexdigest() == source_hash
            print(
                "PASS continuous replay drag, Escape playback restoration, held-screen pixels, selected clip and production MCAP readback:",
                replay_generation,
                selected_out_cursor,
                export_state["replay_request_pending"],
                export_receipt,
                clip_readback,
                held_screenshots,
                flush=True,
            )
            _, stop_replay_controls = capture(
                owned["kCGWindowNumber"], "replay-stop-entry"
            )
            click("Stop replay", stop_replay_controls, owned)
            replay_stopped = session.await_state(
                lambda state: (
                    state.get("phase") == "Completed"
                    and state.get("replay_analysis_ready") == "false"
                    and state.get("replay_request_pending") == "false"
                    and state.get("replay_scrubbing") == "false"
                ),
                timeout=12,
            )
            assert not replay_stopped["replay_analysis_generation"], replay_stopped
            assert hashlib.sha256(replay_source.read_bytes()).hexdigest() == source_hash
            print(
                "PASS production Stop replay disconnects analysis cleanly:",
                replay_stopped,
                flush=True,
            )
            preferences = (
                home / "Library/Application Support/Prophesee Capture/settings.conf"
            )
            session.await_state(
                lambda _: (
                    preferences.is_file()
                    and "accumulation_ms=100" in preferences.read_text()
                    and "fit_to_window=false" in preferences.read_text()
                )
            )
            session.quit()
            relaunch = root / "relaunch"
            relaunch.mkdir()
            reloaded = Session(app, relaunch, home)
            try:
                restored = reloaded.command("status")
                assert restored["phase"] == "Idle", restored
                assert restored["accumulation"] == "100", restored
                assert restored["fit"] == "false", restored
                assert restored["output"] == str(destination), restored
                reloaded.quit()
                print(
                    "PASS actual application restart reloads saved preferences",
                    flush=True,
                )
            finally:
                reloaded.cleanup()
            scenario_status = "passed"
            run("/usr/bin/codesign", "--verify", "--deep", "--strict", str(app))
        finally:
            try:
                dark_mode(original)
                assert dark_mode() == original
                print("Restored original macOS appearance:", original, flush=True)
            finally:
                try:
                    session.cleanup()
                finally:
                    helper.timings["scenario_seconds"] = (
                        time.perf_counter() - scenario_started
                    )
                    receipt = {
                        "status": scenario_status,
                        "artifact": {"app_path": str(app), "main_sha256": main_sha256},
                        "scenario": args.scenario,
                        "evidence_directory": str(root),
                        "test_child_reaped": session.child.poll() is not None,
                        "timings": helper.timings,
                    }
                    (root / "ui-test-timings.json").write_text(
                        json.dumps(receipt, indent=2, sort_keys=True) + "\n"
                    )
                    helper.close()
                    install_native_helper(None)


if __name__ == "__main__":
    raise SystemExit(main())
