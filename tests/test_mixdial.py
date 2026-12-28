import os
import select
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import mixdial as m  # noqa: E402


class Tests(unittest.TestCase):
    def test_report(self):
        self.assertEqual(m.parse_report(bytes([0x45, 100, 40, 0])), (100, 40))
        self.assertIsNone(m.parse_report(bytes([0x44, 100, 40])))
        self.assertIsNone(m.parse_report(bytes([0x45, 200, 40])))
        self.assertIsNone(m.parse_report(b"\x45"))

    @unittest.skipUnless(os.environ.get("MIXDIAL_TEST_SERVER"), "changes the outputs of the running audio server")
    def test_audio_server(self):
        def settles(ok):  # PipeWire answers before the change is visible
            end = time.monotonic() + 2
            while not ok() and time.monotonic() < end:
                time.sleep(0.01)
            self.assertTrue(ok())

        self.assertTrue(m.ensure_channels())
        self.assertFalse(m.ensure_channels())
        self.assertEqual(m.list_sinks()["game_output"][0], "Game")
        for pct in (0, 29, 70, 100):
            m.set_volume("game_output", pct)
            settles(lambda pct=pct: m.list_sinks()["game_output"][1] == pct)
        for on in (True, False):
            m.set_mute("game_output", on)
            settles(lambda on=on: m.is_muted("game_output") == on)
        m.set_volume("no_such_output", 50)  # ignored
        self.assertFalse(m.is_muted("no_such_output"))

    def test_background_lets_go_of_the_appimage(self):
        with tempfile.TemporaryDirectory() as d:
            held, keepalive = os.pipe()  # the AppImage runtime passes one like this
            env = {**os.environ, "APPIMAGE": "/x.AppImage", "XDG_DATA_HOME": d, "XDG_CONFIG_HOME": d,
                   "PULSE_SERVER": "unix:/nonexistent"}
            process = subprocess.Popen([sys.executable, m.__file__, "--background"], env=env, pass_fds=[keepalive])
            self.addCleanup(process.wait)
            self.addCleanup(process.kill)
            os.close(keepalive)
            self.addCleanup(os.close, held)
            self.assertTrue(select.select([held], [], [], 10)[0])  # closed by everyone
            self.assertEqual(Path(d, "mixdial/mixdial.py").read_bytes(), Path(m.__file__).read_bytes())

    def test_only_one_runs(self):
        with mock.patch.object(m, "APP_ID", f"mixdial-test-{os.getpid()}"):
            first = m.claim()
            self.assertIsNone(m.claim())
            first.close()
            code = "import sys, time; sys.path.insert(0, sys.argv[1]); import mixdial as m; m.APP_ID = sys.argv[2]\n" \
                   "lock = m.claim(); print(flush=True); time.sleep(30)"
            other = subprocess.Popen([sys.executable, "-c", code, os.path.dirname(m.__file__), m.APP_ID],
                                     stdout=subprocess.PIPE)
            self.addCleanup(other.stdout.close)
            other.stdout.readline()
            self.assertIsNone(m.claim())
            m.claim(take_over=True).close()
            self.assertEqual(other.wait(5), -signal.SIGTERM)

    def test_find_hidraw(self):
        with tempfile.TemporaryDirectory() as d:
            for name, iface in (("hidraw0", "3"), ("hidraw1", "5")):
                dev = Path(d, "usb", f"1-1:1.{iface}", "0003:1038:22A1.0001")
                dev.mkdir(parents=True)
                Path(d, "class", name).mkdir(parents=True)
                os.symlink(dev, Path(d, "class", name, "device"))
            self.assertEqual(m.find_hidraw(f"{d}/class"), "/dev/hidraw1")

    def test_watch_dial_reads_the_headset(self):
        class Done(Exception):
            pass

        states = []

        def on_dial(*mix):
            self.assertEqual(mix, (100, 40))
            raise Done  # the loop never returns by itself

        with tempfile.TemporaryDirectory() as d:
            fifo = os.path.join(d, "hidraw0")
            os.mkfifo(fifo)
            writer = os.open(fifo, os.O_RDWR | os.O_NONBLOCK)
            self.addCleanup(os.close, writer)
            os.write(writer, bytes([0x45, 100, 40]))
            with mock.patch.object(m, "find_hidraw", return_value=fifo), \
                    mock.patch.object(m, "ensure_channels", return_value=False), self.assertRaises(Done):
                m.watch_dial(lambda *a: states.append(a), on_dial)
        self.assertEqual(states, [("connected", "")])

    def test_device_name(self):
        with tempfile.TemporaryDirectory() as d:
            Path(d, "hidraw1", "device").mkdir(parents=True)
            Path(d, "hidraw1", "device", "uevent").write_text("HID_ID=1\nHID_NAME=SteelSeries Arctis Nova 7\n")
            self.assertEqual(m.device_name("/dev/hidraw1", d), "Arctis Nova 7")
            self.assertEqual(m.device_name("/dev/hidraw9", d), "")

    def test_creates_missing_channels(self):
        plan = m.plan_modules([], " ", "alsa_output.Arctis_Nova_7")
        self.assertEqual([p[1] for p in plan], ["module-null-sink", "module-loopback"] * 2)

    def test_leaves_existing_channels_alone(self):
        self.assertEqual(m.plan_modules(["game_output", "chat_output"], " ", "headset"), [])

    def test_restores_loopback_for_own_sink(self):
        modules = "1 module-null-sink sink_name=game_output x \n"
        plan = m.plan_modules(["game_output", "chat_output"], modules, "headset")
        self.assertEqual([p[1:3] for p in plan], [["module-loopback", "source=game_output.monitor"]])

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

    def test_moves_loopback_when_output_changes(self):
        modules = ("1 module-null-sink sink_name=game_output x \n"
                   "2 module-loopback source=game_output.monitor sink=speakers x \n")
        sinks = ["game_output", "chat_output"]
        self.assertEqual(m.plan_modules(sinks, modules, "speakers"), [])
        plan = m.plan_modules(sinks, modules, "headset")
        self.assertEqual(plan[0], ["unload-module", "2"])
        self.assertIn("sink=headset", plan[1])

    def test_output_without_a_headset(self):
        sinks = ["game_output", "alsa_output.speakers", "x.Arctis_Nova_7"]
        self.assertEqual(m.pick_output(sinks, "alsa_output.speakers"), "x.Arctis_Nova_7")
        self.assertEqual(m.pick_output(sinks[:2], "game_output"), "alsa_output.speakers")
        self.assertIsNone(m.pick_output(["game_output"], "game_output"))

    def test_popup_draws_every_state(self):
        try:
            import cairo
        except ImportError:
            self.skipTest("pycairo missing")
        frames = set()
        for game, chat, muted in ((100, 87, False), (0, 100, False), (100, 87, True)):
            surface = cairo.ImageSurface(cairo.FORMAT_ARGB32, *m.POPUP_SIZE)
            m.draw_popup(cairo.Context(surface), {"values": {"game_output": game, "chat_output": chat},
                                                  "muted": {"game_output": muted, "chat_output": False},
                                                  "colors": m.COLORS})
            frames.add(bytes(surface.get_data()))
        self.assertEqual(len(frames), 3)

    def test_balance(self):
        self.assertEqual(m.split_balance(0), (100, 100))
        self.assertEqual(m.split_balance(-60), (100, 40))
        self.assertEqual(m.split_balance(100), (0, 100))


if __name__ == "__main__":
    unittest.main()
