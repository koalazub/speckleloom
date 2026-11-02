import unittest

from verify_appearance import assert_palette_colors


class ScreenshotPaletteTests(unittest.TestCase):
    def test_exact_light_palette_passes(self):
        measured = {"colors": [{"hex": "f1f3f6"}, {"hex": "ffffff"}]}
        self.assertEqual(
            assert_palette_colors(measured, "f1f3f6", "ffffff"),
            {"f1f3f6": "f1f3f6", "ffffff": "ffffff"},
        )

    def test_observed_monitor_profile_round_trip_allows_one_level(self):
        measured = {"colors": [{"hex": "15181c"}, {"hex": "20232a"}]}
        self.assertEqual(
            assert_palette_colors(measured, "15171b", "202329"),
            {"15171b": "15181c", "202329": "20232a"},
        )

    def test_two_level_color_error_is_rejected(self):
        measured = {"colors": [{"hex": "15191b"}, {"hex": "202329"}]}
        with self.assertRaisesRegex(AssertionError, "maximum channel difference 2"):
            assert_palette_colors(measured, "15171b", "202329")

    def test_wrong_system_theme_is_rejected(self):
        measured = {"colors": [{"hex": "f1f3f6"}, {"hex": "ffffff"}]}
        with self.assertRaisesRegex(AssertionError, "Wrong GPUI palette"):
            assert_palette_colors(measured, "15171b", "202329")

    def test_missing_palette_measurements_are_rejected(self):
        with self.assertRaisesRegex(AssertionError, "no measured palette colors"):
            assert_palette_colors({"colors": []}, "15171b", "202329")
