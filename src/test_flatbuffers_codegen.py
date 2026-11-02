from __future__ import annotations

import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
CODEGEN = ROOT / "tools" / "flatbuffers_codegen.py"


def tree_bytes(directory: pathlib.Path) -> dict[str, bytes]:
    return {
        path.relative_to(directory).as_posix(): path.read_bytes()
        for path in sorted(directory.rglob("*"))
        if path.is_file()
    }


class FlatBuffersCodegenTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory(dir=os.environ.get("TMPDIR"))
        self.addCleanup(self.temporary.cleanup)
        self.scratch = pathlib.Path(self.temporary.name)

    def fixture_root(self) -> pathlib.Path:
        root = self.scratch / "fixture"
        (root / "tools").mkdir(parents=True)
        shutil.copy2(
            ROOT / "tools" / "flatbuffers-codegen.conf",
            root / "tools" / "flatbuffers-codegen.conf",
        )
        shutil.copytree(ROOT / "protocol", root / "protocol")
        shutil.copytree(ROOT / "src" / "fbgen", root / "src" / "fbgen")
        return root

    def run_codegen(
        self,
        command: str,
        root: pathlib.Path,
        environment: dict[str, str] | None = None,
    ) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, "-B", str(CODEGEN), command, "--root", str(root)],
            check=False,
            capture_output=True,
            text=True,
            env=os.environ.copy() if environment is None else environment.copy(),
            timeout=60,
        )

    def assert_fixture_drift(self, mutation: str, message: str) -> None:
        root = self.fixture_root()
        generated = root / "src" / "fbgen"
        files_before = tree_bytes(generated)
        if mutation == "changed":
            target = generated / sorted(files_before)[0]
            target.write_bytes(target.read_bytes() + b"\n")
        elif mutation == "missing":
            (generated / sorted(files_before)[0]).unlink()
        else:
            (generated / "UnexpectedGeneratedFile.py").write_bytes(b"stale fixture\n")
        before_check = tree_bytes(generated)
        result = self.run_codegen("check", root)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn(message, result.stdout + result.stderr)
        self.assertEqual(tree_bytes(generated), before_check)
        self.assertEqual(tree_bytes(ROOT / "src" / "fbgen"), files_before)

    def test_checked_in_python_bindings_match_real_pinned_flatc(self) -> None:
        source = tree_bytes(ROOT / "src" / "fbgen")
        result = self.run_codegen("check", ROOT)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("Python bindings current:", result.stdout)
        self.assertIn("flatc version 25.12.19", result.stdout)
        self.assertEqual(tree_bytes(ROOT / "src" / "fbgen"), source)

    def test_two_independent_clean_generations_are_byte_identical(self) -> None:
        source = tree_bytes(ROOT / "src" / "fbgen")
        result = self.run_codegen("reproducible", ROOT)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("Python codegen reproducible:", result.stdout)
        self.assertIn("flatc version 25.12.19", result.stdout)
        self.assertEqual(tree_bytes(ROOT / "src" / "fbgen"), source)

    def test_clean_process_round_trips_real_accessors_through_production_bootstrap(
        self,
    ) -> None:
        code = "\n".join(
            (
                "import importlib, pathlib, sys",
                "source = pathlib.Path(sys.argv[1]).resolve()",
                "sys.path.insert(0, str(source / 'src'))",
                "import binding_bootstrap, capture_protocol, configuration",
                "from test_configuration import FIXTURE_STATE",
                "modules = binding_bootstrap.load_bundled_wire_bindings()",
                "assert modules == binding_bootstrap.load_bundled_wire_bindings()",
                "generated_root = (source / 'src' / 'fbgen').resolve()",
                "assert pathlib.Path(capture_protocol.__file__).resolve() == source / 'src' / 'capture_protocol.py'",
                "assert pathlib.Path(configuration.__file__).resolve() == source / 'src' / 'configuration.py'",
                "assert all(pathlib.Path(module.__file__).resolve().is_relative_to(generated_root) for module in modules)",
                "ready_packet = capture_protocol.encode_ready(capture_protocol.FbSource.Source.Synthetic, capture_protocol.DeviceInfo('fixture-camera', 'serial-1', 64, 48), 123)",
                "ready_envelope = capture_protocol.FbEnvelope.Envelope.GetRootAs(ready_packet, 4)",
                "assert ready_envelope.PayloadType() == capture_protocol.FbPayload.Payload.SessionReady",
                "ready_payload = ready_envelope.Payload()",
                "ready = capture_protocol.FbSessionReady.SessionReady()",
                "ready.Init(ready_payload.Bytes, ready_payload.Pos)",
                "assert ready.Source() == capture_protocol.FbSource.Source.Synthetic",
                "assert ready.Device().Name() == b'fixture-camera'",
                "assert ready.SensorClockUs() == 123",
                "devices_packet = capture_protocol.encode_devices([capture_protocol.DeviceInfo('first', 'serial-1'), capture_protocol.DeviceInfo('second', 'serial-2')])",
                "devices_envelope = capture_protocol.FbEnvelope.Envelope.GetRootAs(devices_packet, 4)",
                "assert devices_envelope.PayloadType() == capture_protocol.FbPayload.Payload.DeviceList",
                "devices_payload = devices_envelope.Payload()",
                "device_list = capture_protocol.FbDeviceList.DeviceList()",
                "device_list.Init(devices_payload.Bytes, devices_payload.Pos)",
                "assert device_list.DevicesLength() == 2",
                "assert [device_list.Devices(index).Name() for index in range(2)] == [b'first', b'second']",
                "state_packet = configuration.encode_configuration_state(FIXTURE_STATE)",
                "state_envelope = configuration.FbEnvelope.Envelope.GetRootAs(state_packet, 4)",
                "assert state_envelope.PayloadType() == configuration.FbPayload.Payload.ConfigurationState",
                "state_payload = state_envelope.Payload()",
                "state = configuration.FbConfigurationState.ConfigurationState()",
                "state.Init(state_payload.Bytes, state_payload.Pos)",
                "requested = state.Requested()",
                "assert requested.Biases().Pr() == 7",
                "assert requested.XMaskLength() == 20 and requested.XMask(0) == 1",
                "assert state.Transport().Ring().BufferLength() == 131072",
                "assert state.Visualization().DisplayMode() == configuration.FbDisplayMode.DisplayMode.Automatic",
                "assert state.ApplyStatus() == configuration.FbApplyStatus.ApplyStatus.AppliedUnverified",
                "assert configuration.decode_configuration_state(state_packet, expected_generation=41, last_request_id=8) == FIXTURE_STATE",
                "implementation = importlib.import_module('capture_generated')",
                "assert pathlib.Path(implementation.__file__).resolve() == generated_root / 'capture_generated.py'",
            )
        )
        result = subprocess.run(
            [sys.executable, "-I", "-B", "-c", code, str(ROOT)],
            check=False,
            capture_output=True,
            text=True,
            cwd=self.scratch,
            timeout=60,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_runtime_bytecode_preserves_source_checks_and_unexpected_cache_sources_fail(
        self,
    ) -> None:
        root = self.fixture_root()
        generated = root / "src" / "fbgen"
        generation = self.run_codegen("generate", root)
        self.assertEqual(
            generation.returncode, 0, generation.stdout + generation.stderr
        )
        source = tree_bytes(generated)
        self.assertFalse(any(path.endswith(".pyc") for path in source))
        environment = os.environ.copy()
        environment.pop("PYTHONDONTWRITEBYTECODE", None)
        imported = subprocess.run(
            [
                sys.executable,
                "-I",
                "-c",
                "import pathlib,sys; root=pathlib.Path(sys.argv[1]).resolve(); sys.path.insert(0,str(root)); import capture_generated; assert pathlib.Path(capture_generated.__file__).resolve()==root/'capture_generated.py'; assert not sys.dont_write_bytecode",
                str(generated),
            ],
            check=False,
            capture_output=True,
            text=True,
            env=environment,
            timeout=60,
        )
        self.assertEqual(imported.returncode, 0, imported.stdout + imported.stderr)
        cached = tree_bytes(generated)
        self.assertTrue(any(path.endswith(".pyc") for path in cached))
        self.assertTrue(
            all(cached[path] == content for path, content in source.items())
        )
        checked = self.run_codegen("check", root)
        self.assertEqual(checked.returncode, 0, checked.stdout + checked.stderr)
        self.assertEqual(tree_bytes(generated), cached)
        stale_source = generated / "__pycache__" / "UnexpectedGeneratedFile.py"
        stale_source.write_bytes(b"stale fixture\n")
        before_rejection = tree_bytes(generated)
        rejected = self.run_codegen("check", root)
        self.assertNotEqual(rejected.returncode, 0)
        self.assertIn("stale", rejected.stdout + rejected.stderr)
        self.assertEqual(tree_bytes(generated), before_rejection)

    def test_missing_flatc_fails_closed_without_path_fallback(self) -> None:
        source = tree_bytes(ROOT / "src" / "fbgen")
        environment = os.environ.copy()
        environment.pop("FLATC", None)
        result = self.run_codegen("check", ROOT, environment)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("PATH lookup is disabled", result.stderr)
        self.assertEqual(tree_bytes(ROOT / "src" / "fbgen"), source)

    def test_changed_generated_file_fails_without_repairing_fixture(self) -> None:
        self.assert_fixture_drift("changed", "changed:")

    def test_missing_generated_file_fails_without_repairing_fixture(self) -> None:
        self.assert_fixture_drift("missing", "missing:")

    def test_stale_generated_file_fails_without_repairing_fixture(self) -> None:
        self.assert_fixture_drift("stale", "stale:")


if __name__ == "__main__":
    unittest.main()
