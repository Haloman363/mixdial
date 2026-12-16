import os
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import mixdial as m  # noqa: E402


class Tests(unittest.TestCase):
    def test_report(self):
        self.assertEqual(m.parse_report(bytes([0x45, 100, 40, 0])), (100, 40))
        self.assertIsNone(m.parse_report(bytes([0x44, 100, 40])))
        self.assertIsNone(m.parse_report(bytes([0x45, 200, 40])))
        self.assertIsNone(m.parse_report(b"\x45"))

    def test_volume(self):
        self.assertEqual(m.parse_volume("Volume: front-left: 45875 /  70% / -9.29 dB"), 70)
        self.assertIsNone(m.parse_volume(""))

    def test_find_hidraw(self):
        with tempfile.TemporaryDirectory() as d:
            for name, iface in (("hidraw0", "3"), ("hidraw1", "5")):
                dev = Path(d, "usb", f"1-1:1.{iface}", "0003:1038:22A1.0001")
                dev.mkdir(parents=True)
                Path(d, "class", name).mkdir(parents=True)
                os.symlink(dev, Path(d, "class", name, "device"))
            self.assertEqual(m.find_hidraw(f"{d}/class"), "/dev/hidraw1")

    def test_creates_missing_channels(self):
        plan = m.plan_modules([], " ", "alsa_output.Arctis_Nova_7")
        self.assertEqual([p[0] for p in plan], ["module-null-sink", "module-loopback"] * 2)

    def test_leaves_existing_channels_alone(self):
        self.assertEqual(m.plan_modules(["game_output", "chat_output"], " ", "headset"), [])

    def test_restores_loopback_for_own_sink(self):
        modules = "1 module-null-sink sink_name=game_output x \n"
        plan = m.plan_modules(["game_output", "chat_output"], modules, "headset")
        self.assertEqual([p[:2] for p in plan], [["module-loopback", "source=game_output.monitor"]])

    def test_labels_and_launcher(self):
        self.assertEqual(m.mix_label(100, 100), "Balanced")
        self.assertEqual(m.mix_label(40, 100), "Chat +60")
        self.assertIn('Exec="/a b.AppImage" --background\n', m.desktop_entry('"/a b.AppImage" --background'))

    def test_settings_reject_junk(self):
        s = m.clean_settings({"popup": "no", "background": False, "evil": 1,
                              "colors": {"game_output": "red; } *{", "chat_output": "#112233"},
                              "targets": {"game_output": "--help", "chat_output": "music_output"}})
        self.assertEqual((s["popup"], s["background"]), (True, False))
        self.assertEqual(s["colors"], {"game_output": "#8c6bff", "chat_output": "#112233"})
        self.assertEqual(s["targets"], {"game_output": "game_output", "chat_output": "music_output"})
        self.assertNotIn("evil", s)
        self.assertEqual(m.clean_settings([1]), m.clean_settings({}))


if __name__ == "__main__":
    unittest.main()
