import unittest
from pathlib import Path

from tools.ci.verify_ios_scene3d import verify


def fixture(moved=False, water=True, roofs=True, portrait=False):
    pixels = bytearray(200 * 100 * 4)
    for y in range(100):
        for x in range(200):
            rgb = (50, 130, 40)
            if water and 43 <= y < 48:
                rgb = (20, 180, 230)
            if roofs and x % 20 < 7 and (y < 38 or y > 60):
                rgb = (180, 50, 30)
            if moved and 90 <= x < 96 and 54 <= y < 60:
                rgb = (255, 255, 255)
            index = (199 - x) * 100 + y if portrait else y * 200 + x
            pixels[index * 4:index * 4 + 4] = bytes((*rgb, 255))
    return (100, 200, pixels) if portrait else (200, 100, pixels)


class Scene3DSimulatorTests(unittest.TestCase):
    def test_live_landscape_and_hardware_portrait_captures(self):
        for portrait in (False, True):
            result = verify(fixture(portrait=portrait), fixture(moved=True, portrait=portrait))
            self.assertEqual(result["changed_samples"], 36)
            self.assertFalse(result["physical_device_qualified"])

    def test_rejects_frozen_or_missing_second_scene(self):
        with self.assertRaisesRegex(ValueError, "advance"):
            verify(fixture(), fixture())
        for missing in (fixture(water=False), fixture(roofs=False)):
            with self.assertRaisesRegex(ValueError, "missing"):
                verify(fixture(), missing)

    def test_workflow_uses_real_sample_and_distinguishes_unsupported_metal(self):
        root = Path(__file__).resolve().parents[2]
        workflow = (root / ".github/workflows/ios-presentation-simulator.yml").read_text()
        helper = (root / "tools/ci/build_ios_package.sh").read_text()
        self.assertIn("STASIS_IOS_SIMULATOR_ACCEPTANCE: scene3d", workflow)
        self.assertIn("build_ios_package.sh samples/river_market", workflow)
        self.assertIn("MTLCreateSystemDefaultDevice()", helper)
        self.assertIn('"result":"unsupported"', helper)
        self.assertIn("verify_ios_scene3d.py", helper)
        self.assertIn("scene3d-retained.png", helper)


if __name__ == "__main__":
    unittest.main()
