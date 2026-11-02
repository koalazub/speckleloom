import pathlib
import tempfile
import unittest

from verify_ui_interaction import (
    FOCUSED_SCENARIOS,
    SCENARIO_RUNNERS,
    aerospace_cli_from_inventory,
    run_clipping_scenario,
    run_diagnostics_scenario,
    run_layout_scenario,
    run_recording_scenario,
    run_replay_drag_scenario,
    run_settings_scenario,
    run_telemetry_scenario,
    scenario_plan,
)


class ScenarioPlanTests(unittest.TestCase):
    def test_window_manager_inventory_uses_only_one_installed_executable(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            executable = root / "AeroSpace with spaces" / "bin" / "aerospace"
            executable.parent.mkdir(parents=True)
            executable.touch()
            executable.chmod(0o700)
            inventory = "\n".join(
                [
                    str(root / "missing" / "bin" / "aerospace"),
                    str(executable),
                    str(executable),
                ]
            )
            self.assertEqual(
                aerospace_cli_from_inventory(inventory), str(executable.resolve())
            )
            executable.chmod(0o600)
            self.assertIsNone(aerospace_cli_from_inventory(inventory))
            executable.chmod(0o700)
            other = root / "another" / "bin" / "aerospace"
            other.parent.mkdir(parents=True)
            other.touch()
            other.chmod(0o700)
            with self.assertRaisesRegex(RuntimeError, "multiple AeroSpace executables"):
                aerospace_cli_from_inventory(f"{executable}\n{other}")

    def test_focused_selections_resolve_to_their_production_scenario(self):
        expected = {
            "layout": run_layout_scenario,
            "diagnostics": run_diagnostics_scenario,
            "telemetry": run_telemetry_scenario,
            "recording": run_recording_scenario,
            "replay-drag": run_replay_drag_scenario,
            "clipping": run_clipping_scenario,
            "settings": run_settings_scenario,
        }
        self.assertEqual(tuple(SCENARIO_RUNNERS), FOCUSED_SCENARIOS)
        self.assertEqual(SCENARIO_RUNNERS, expected)
        for name in FOCUSED_SCENARIOS:
            with self.subTest(scenario=name):
                self.assertEqual(scenario_plan(name), (name,))

    def test_all_preserves_the_full_journey_and_preflight_stays_separate(self):
        self.assertEqual(scenario_plan("all"), ("all",))
        self.assertEqual(scenario_plan("preflight"), ())
        self.assertNotIn("preflight", FOCUSED_SCENARIOS)

    def test_unknown_scenario_is_rejected(self):
        with self.assertRaisesRegex(ValueError, "Unknown UI scenario"):
            scenario_plan("unknown")


if __name__ == "__main__":
    unittest.main()
