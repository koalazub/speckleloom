from __future__ import annotations

import pathlib
import subprocess
import sys
import unittest


class ReplayImportTests(unittest.TestCase):
    def test_replay_reader_initializes_its_own_generated_bindings(self):
        source = pathlib.Path(__file__).resolve().parent
        result = subprocess.run(
            [
                sys.executable,
                "-I",
                "-B",
                "-c",
                "import pathlib,sys; sys.path.insert(0,sys.argv[1]); import capture_replay; assert pathlib.Path(capture_replay.__file__).resolve()==pathlib.Path(sys.argv[1])/'capture_replay.py'",
                str(source),
            ],
            capture_output=True,
            text=True,
            timeout=15,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
