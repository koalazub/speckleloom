from __future__ import annotations

import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SOURCE = Path(__file__).resolve().parent


class GeneratedBindingBootstrapTests(unittest.TestCase):
    def test_isolated_relocated_import_uses_bundled_generated_bindings(self):
        with tempfile.TemporaryDirectory() as temporary:
            relocated = Path(temporary) / "relocated" / "src"
            relocated.mkdir(parents=True)
            shutil.copy2(SOURCE / "binding_bootstrap.py", relocated)
            shutil.copy2(SOURCE / "capture_protocol.py", relocated)
            shutil.copy2(SOURCE / "capture_replay.py", relocated)
            shutil.copytree(SOURCE / "fbgen", relocated / "fbgen")
            code = "\n".join(
                (
                    "import io, pathlib, struct, sys",
                    "source = pathlib.Path(sys.argv[1]).resolve()",
                    "production_source = pathlib.Path(sys.argv[2]).resolve()",
                    "sys.path[:0] = [str(source), str(production_source)]",
                    "import capture_replay",
                    "import binding_bootstrap, capture_protocol",
                    "modules = binding_bootstrap.load_bundled_wire_bindings()",
                    "assert modules == binding_bootstrap.load_bundled_wire_bindings()",
                    "assert all(pathlib.Path(module.__file__).resolve().is_relative_to(source / 'fbgen') for module in modules)",
                    "assert hasattr(capture_protocol.FbSource.Source, 'Camera')",
                    "command = capture_protocol.Command(capture_protocol.CommandKind.PAUSE_PREVIEW, 'relocated', 75)",
                    "packet = capture_protocol.encode_command(command)",
                    "assert capture_protocol.decode_command(packet) == command",
                    "try:",
                    "    capture_protocol.decode_command(packet[:-1])",
                    "except ValueError:",
                    "    pass",
                    "else:",
                    "    raise AssertionError('truncated command accepted')",
                    "try:",
                    "    capture_protocol.read_packet(io.BytesIO(struct.pack('<I', capture_protocol.MAX_PACKET_BYTES)))",
                    "except ValueError:",
                    "    pass",
                    "else:",
                    "    raise AssertionError('oversized envelope accepted')",
                )
            )
            subprocess.run(
                [sys.executable, "-I", "-B", "-c", code, str(relocated), str(SOURCE)],
                check=True,
                capture_output=True,
                text=True,
                cwd=temporary,
            )


if __name__ == "__main__":
    unittest.main()
