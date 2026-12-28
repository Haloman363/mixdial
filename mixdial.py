#!/usr/bin/env python3
"""Mixdial: game / chat balance on Linux. Built for the SteelSeries Arctis Nova 7 dial, works without it.

GUI: ./mixdial.py    Start hidden: ./mixdial.py --background    Try without a headset: ./mixdial.py --demo

Protocol (USB interface 5, confirmed on VID:PID 1038:22A1): each report is
[0x45, game_0_100, chat_0_100, ...padding].
"""
import ctypes as C
import json
import math
import os
import re
import select
import signal
import socket
import struct
import subprocess
import sys
import threading
import time
from pathlib import Path

VERSION = "0.4.1"
if "--version" in sys.argv:
    print(f"Mixdial {VERSION}")
    sys.exit(0)

APP_ID = "io.github.haloman363.Mixdial"
SITE = "https://mixdial.haloman.meme"
VENDOR_PRODUCT = "1038:22A1"
CHANNELS = {"game_output": "Game", "chat_output": "Chat"}
HEADSET_MATCH = "Arctis_Nova_7"
COLORS = {"game_output": "#8c6bff", "chat_output": "#2ee6a6"}
PRESETS = (0, 25, 50, 75, 100)  # slider ticks
UDEV_FIX = ("echo 'KERNEL==\"hidraw*\", ATTRS{idVendor}==\"1038\", ATTRS{idProduct}==\"22a1\", TAG+=\"uaccess\"' "
            "| sudo tee /etc/udev/rules.d/70-mixdial.rules && sudo udevadm control --reload && sudo udevadm trigger")
DEMO = "--demo" in sys.argv  # fake dial values; never touches audio or the device
BACKGROUND = "--background" in sys.argv and not DEMO  # no window yet

HERE = Path(__file__).resolve().parent
CONFIG = Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config")
DATA = Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local/share")
SETTINGS = CONFIG / "mixdial/settings.json"
AUTOSTART = CONFIG / "autostart" / f"{APP_ID}.desktop"
MENU = DATA / "applications" / f"{APP_ID}.desktop"


# ---- device and audio (no GTK) -----------------------------------------------

def parse_report(data):
    """(game, chat) percentages from a HID report, or None if it is something else."""
    if len(data) < 3 or data[0] != 0x45 or data[1] > 100 or data[2] > 100:
        return None
    return data[1], data[2]


def find_hidraw(base="/sys/class/hidraw"):
    try:
        entries = os.listdir(base)
    except FileNotFoundError:
        return None
    for name in entries:
        target = os.path.realpath(os.path.join(base, name, "device"))
        if VENDOR_PRODUCT in target.upper() and os.path.basename(os.path.dirname(target)).endswith(":1.5"):
            return os.path.join("/dev", name)
    return None


# Layouts from pulse/introspect.h, a stable ABI. Keep them nested: C pads after each inner struct.
class SampleSpec(C.Structure):
    _fields_ = [("format", C.c_int), ("rate", C.c_uint32), ("channels", C.c_uint8)]


class ChannelMap(C.Structure):
    _fields_ = [("channels", C.c_uint8), ("map", C.c_int * 32)]


class Volume(C.Structure):
    _fields_ = [("channels", C.c_uint8), ("values", C.c_uint32 * 32)]


class SinkInfo(C.Structure):  # the start of pa_sink_info
    _fields_ = [("name", C.c_char_p), ("index", C.c_uint32), ("description", C.c_char_p), ("spec", SampleSpec),
                ("map", ChannelMap), ("owner_module", C.c_uint32), ("volume", Volume), ("mute", C.c_int)]


class ModuleInfo(C.Structure):  # the start of pa_module_info
    _fields_ = [("index", C.c_uint32), ("name", C.c_char_p), ("argument", C.c_char_p)]


class ServerInfo(C.Structure):  # the start of pa_server_info
    _fields_ = [(name, C.c_char_p) for name in ("user", "host", "version", "server")] + [
        ("spec", SampleSpec), ("default_sink", C.c_char_p)]


NOTIFY = C.CFUNCTYPE(None, C.c_void_p, C.c_void_p)
EVENT = C.CFUNCTYPE(None, C.c_void_p, C.c_int, C.c_uint32, C.c_void_p)
SINKS = C.CFUNCTYPE(None, C.c_void_p, C.POINTER(SinkInfo), C.c_int, C.c_void_p)
MODULES = C.CFUNCTYPE(None, C.c_void_p, C.POINTER(ModuleInfo), C.c_int, C.c_void_p)
SERVER = C.CFUNCTYPE(None, C.c_void_p, C.POINTER(ServerInfo), C.c_void_p)
INDEX = C.CFUNCTYPE(None, C.c_void_p, C.c_uint32, C.c_void_p)
SUCCESS = C.CFUNCTYPE(None, C.c_void_p, C.c_int, C.c_void_p)
READY, FAILED = 4, 5  # pa_context_state


class Pulse:
    """One open connection to PipeWire or PulseAudio. Usable from any thread; does nothing while the server is away."""

    def __init__(self):
        self.lib = self.context = None
        self.channels = {}  # sink name: channel count
        self.wake, self.waker = os.pipe2(os.O_NONBLOCK | os.O_CLOEXEC)  # readable when the outputs changed
        if DEMO:
            return
        try:
            self.lib = C.CDLL("libpulse.so.0")
        except OSError:
            return
        for name in ("threaded_mainloop_new", "threaded_mainloop_get_api", "context_new", "context_subscribe",
                     "context_get_sink_info_list", "context_get_sink_info_by_name", "context_get_module_info_list",
                     "context_get_server_info", "context_load_module", "context_unload_module",
                     "context_set_sink_volume_by_name", "context_set_sink_mute_by_name"):
            getattr(self.lib, f"pa_{name}").restype = C.c_void_p
        self.on_state, self.on_event = NOTIFY(self.state_changed), EVENT(self.event)  # C keeps pointers to these
        self.loop = C.c_void_p(self.lib.pa_threaded_mainloop_new())
        self.lib.pa_threaded_mainloop_start(self.loop)

    def __enter__(self):
        self.lib.pa_threaded_mainloop_lock(self.loop)

    def __exit__(self, *_):
        self.lib.pa_threaded_mainloop_unlock(self.loop)

    def changed(self):
        try:
            os.write(self.waker, b"x")
        except BlockingIOError:
            pass  # already full of wake-ups

    def state_changed(self, context, _):
        if self.lib.pa_context_get_state(C.c_void_p(context)) >= FAILED:
            self.changed()
        self.lib.pa_threaded_mainloop_signal(self.loop, 0)

    def event(self, _, kind, index, __):
        if kind & 0x3f != 0x10:  # a sink's own volume changing is not interesting
            self.changed()

    def ready(self):
        """Connect if needed. Call with the lock held."""
        lib = self.lib
        state = lib.pa_context_get_state(self.context) if self.context else FAILED
        if state >= FAILED:
            if self.context:
                lib.pa_context_unref(self.context)
            api = C.c_void_p(lib.pa_threaded_mainloop_get_api(self.loop))
            self.context = C.c_void_p(lib.pa_context_new(api, b"Mixdial"))
            lib.pa_context_set_state_callback(self.context, self.on_state, None)
            lib.pa_context_set_subscribe_callback(self.context, self.on_event, None)
            lib.pa_context_connect(self.context, None, 0, None)
            while (state := lib.pa_context_get_state(self.context)) < READY:
                lib.pa_threaded_mainloop_wait(self.loop)
            if state == READY:
                self.send("subscribe", 0x91, None, None)  # sinks, modules, server
        return state == READY

    def send(self, function, *args):
        """Queue a request without waiting for the answer. Call with the lock held."""
        op = getattr(self.lib, f"pa_context_{function}")(self.context, *args)
        if op:
            self.lib.pa_operation_unref(C.c_void_p(op))
        return bool(op)

    def ask(self, kind, function, *args):
        """Send a request and wait. Returns read(item) for every item the server answers with."""
        if not self.lib:
            return []
        items, done = [], []
        read = {SINKS: lambda i: (i.name.decode(errors="replace"), (i.description or i.name).decode(errors="replace"),
                                  (i.volume.values[0] * 100 + 32768) // 65536, bool(i.mute), i.volume.channels),
                MODULES: lambda i: (i.index, (i.name or b"").decode(), (i.argument or b"").decode(errors="replace")),
                SERVER: lambda i: (i.default_sink or b"").decode()}.get(kind)

        def answer(_, item, *rest):
            if read and item:
                items.append(read(item.contents))
            if len(rest) < 2 or rest[0]:  # lists end with a non-zero marker
                done.append(True)
                self.lib.pa_threaded_mainloop_signal(self.loop, 0)

        callback = kind(answer)
        with self:
            if self.ready() and self.send(function, *args, callback, None):
                while not done and self.lib.pa_context_get_state(self.context) == READY:
                    self.lib.pa_threaded_mainloop_wait(self.loop)
        return items

    def sinks(self, name=None):
        """[(name, description, volume in %, muted, channels)] for one output, or all of them."""
        found = (self.ask(SINKS, "get_sink_info_by_name", name.encode()) if name
                 else self.ask(SINKS, "get_sink_info_list"))
        self.channels.update((s[0], s[4]) for s in found)
        return found


pulse = Pulse()


def is_muted(sink):
    return any(s[3] for s in pulse.sinks(sink))


def set_volume(sink, pct):
    if not pulse.lib:
        return
    count = pulse.channels.get(sink) or next((s[4] for s in pulse.sinks(sink)), 0)
    if not count:
        return  # no such output
    volume = Volume(count, (C.c_uint32 * 32)(*[65536 * pct // 100] * count))
    with pulse:
        if pulse.ready():
            pulse.send("set_sink_volume_by_name", sink.encode(), C.byref(volume), None, None)


def set_mute(sink, on):
    if pulse.lib:
        with pulse:
            if pulse.ready():
                pulse.send("set_sink_mute_by_name", sink.encode(), int(on), None, None)


def list_sinks():
    """{sink name: (human description, volume in %, muted)} for every output."""
    if DEMO:
        return {f"{label.lower()}_output": (label, None, False) for label in ("Game", "Chat", "Music")}
    return {s[0]: s[1:4] for s in pulse.sinks()}


def pick_output(sinks, default):
    """Where Game and Chat should be heard: the Arctis if present, else the default output."""
    headset = next((s for s in sinks if HEADSET_MATCH in s), None)
    if headset:
        return headset
    if default in sinks and default not in CHANNELS:  # a channel looped into itself would feed back
        return default
    return next((s for s in sinks if s.startswith(("alsa_output", "bluez_output"))), None)


def plan_modules(sinks, modules, output):
    """pactl-style commands needed so both channels exist and reach the output.

    Sinks somebody else set up (a PipeWire config, say) are left alone.
    """
    plan = []
    for sink, label in CHANNELS.items():
        ours = f"sink_name={sink} " in modules
        if sink not in sinks:
            plan.append(["load-module", "module-null-sink", f"sink_name={sink}",
                         f"sink_properties=device.description={label}"])
            ours = True
        if not (ours and output):
            continue
        loops = [line for line in modules.splitlines()
                 if "module-loopback" in line and f"source={sink}.monitor " in line]
        if any(f"sink={output} " in line for line in loops):
            continue
        plan.extend(["unload-module", line.split()[0]] for line in loops)  # it points at the old output
        plan.append(["load-module", "module-loopback", f"source={sink}.monitor", f"sink={output}",
                     "latency_msec=20", "sink_dont_move=true", "source_dont_move=true"])
    return plan


def ensure_channels():
    """Create or re-route the channels. True if anything changed."""
    pulse.channels.clear()  # an output can come back with another channel count
    sinks = [s[0] for s in pulse.sinks()]
    default = pulse.ask(SERVER, "get_server_info")
    if not default:
        return False  # no audio server right now
    modules = "".join(f"{index} {name} {argument} \n" for index, name, argument in
                      pulse.ask(MODULES, "get_module_info_list"))
    plan = plan_modules(sinks, modules, pick_output(sinks, default[0]))
    for command, name, *args in plan:
        if command == "load-module":
            pulse.ask(INDEX, "load_module", name.encode(), " ".join(args).encode())
        else:
            pulse.ask(SUCCESS, "unload_module", int(name))
    if plan:
        time.sleep(0.05)  # WirePlumber restores a new output's old volume within 10 ms, over anything set before that
    return bool(plan)


def device_name(path, base="/sys/class/hidraw"):
    """'Arctis Nova 7' for /dev/hidrawN, or '' if the kernel does not say."""
    try:
        text = Path(base, os.path.basename(path), "device/uevent").read_text()
    except OSError:
        return ""
    m = re.search(r"^HID_NAME=(?:SteelSeries )?(.+)$", text, re.M)
    return m.group(1).strip() if m else ""


def watch_dial(on_state, on_dial):
    """Blocking loop: keep the channels alive, report connection state and every dial change."""
    shown, checked, due = None, 0.0, 0.0

    def check(state, name=""):
        """Look after the outputs if they changed. Returns how many seconds the next look can wait."""
        nonlocal shown, checked, due
        now = time.monotonic()
        try:
            os.read(pulse.wake, 65536)
            due = min(due, max(now + 0.2, checked + 1))  # let a burst settle, and look at most once a second
        except BlockingIOError:
            pass  # nothing changed
        changed = False
        if now >= due:
            checked, due = now, now + 60  # the minute is a safety net, changes wake us
            changed = ensure_channels()
        if changed or (state, name) != shown:
            shown = (state, name)
            on_state(state, name)
        return max(due - time.monotonic(), 0)

    while True:
        path = find_hidraw()
        if not path:
            check("searching")
            time.sleep(3)
            continue
        try:
            fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
        except PermissionError:
            check("denied")
            time.sleep(3)
            continue
        except OSError:
            time.sleep(2)
            continue
        try:
            name = device_name(path)
            last = None
            while True:
                if fd not in select.select([fd, pulse.wake], [], [], check("connected", name))[0]:
                    continue
                data = os.read(fd, 64)
                if not data:
                    break
                mix = parse_report(data)
                if mix and mix != last:
                    last = mix
                    on_dial(*mix)
        except OSError:
            pass
        finally:
            os.close(fd)
        time.sleep(2)


# ---- desktop files -----------------------------------------------------------

def launch_command():
    appimage = os.environ.get("APPIMAGE")
    if appimage:
        return f'"{appimage}"'
    return f'/usr/bin/python3 "{Path(__file__).resolve()}"'


def desktop_entry(command):
    return ("[Desktop Entry]\nType=Application\nName=Mixdial\nComment=Balance game audio against voice chat\n"
            f"Exec={command}\nIcon={APP_ID}\nCategories=AudioVideo;Audio;\nTerminal=false\n")


def write_launcher(path, command):
    icon = DATA / "icons/hicolor/scalable/apps" / f"{APP_ID}.svg"
    for p in (path, icon):
        p.parent.mkdir(parents=True, exist_ok=True)
    icon.write_bytes((HERE / f"{APP_ID}.svg" if (HERE / f"{APP_ID}.svg").exists()
                      else HERE / "data" / f"{APP_ID}.svg").read_bytes())
    path.write_text(desktop_entry(command))


def clean_settings(raw):
    """Defaults overlaid with whatever in raw is valid. raw may come from an imported file."""
    base = {"popup": True, "background": True, "instant": False, "setup_done": False,
            "colors": dict(COLORS), "targets": {key: key for key in CHANNELS}}
    if not isinstance(raw, dict):
        return base
    for key in ("popup", "background", "instant", "setup_done"):
        if isinstance(raw.get(key), bool):
            base[key] = raw[key]
    # colors end up in CSS and targets in pactl arguments, so both are checked
    for group, pattern in (("colors", r"#[0-9a-fA-F]{6}"), ("targets", r"[A-Za-z0-9_][\w.:+-]*")):
        values = raw.get(group)
        for key in CHANNELS:
            value = values.get(key) if isinstance(values, dict) else None
            if isinstance(value, str) and re.fullmatch(pattern, value):
                base[group][key] = value
    return base


def load_settings():
    try:
        return clean_settings(json.loads(SETTINGS.read_text()))
    except (OSError, ValueError):
        return clean_settings({})


def save_settings(settings):
    SETTINGS.parent.mkdir(parents=True, exist_ok=True)
    tmp = SETTINGS.with_suffix(".tmp")
    tmp.write_text(json.dumps(settings, indent=2))
    tmp.replace(SETTINGS)


def set_autostart(on):
    if on:
        write_launcher(AUTOSTART, f"{launch_command()} --background")
    else:
        AUTOSTART.unlink(missing_ok=True)


def claim(take_over=False):
    """Hold this user's Mixdial name until exit. None if another Mixdial has it, unless take_over stops that one."""
    name = f"\0{APP_ID}.{os.getuid()}"  # abstract: no file, and the kernel frees it when we die
    for _ in range(200):
        lock = socket.socket(socket.AF_UNIX)
        try:
            lock.bind(name)
            lock.listen()
            return lock
        except OSError:
            lock.close()
        if not take_over:
            return None
        try:
            with socket.socket(socket.AF_UNIX) as peer:
                peer.connect(name)
                pid = struct.unpack("3i", peer.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))[0]
            os.kill(pid, signal.SIGTERM)
        except OSError:
            pass  # it is starting or already gone
        time.sleep(0.01)
    return None


def leave_appimage():
    """Carry on from a copy of this file, because a running AppImage cannot be updated ("Text file busy")."""
    copy = DATA / "mixdial/mixdial.py"
    if not os.environ.get("APPIMAGE") or HERE == copy.parent.resolve():
        return
    try:
        copy.parent.mkdir(parents=True, exist_ok=True)
        tmp = copy.with_suffix(".tmp")
        tmp.write_bytes(Path(__file__).read_bytes())
        tmp.replace(copy)
    except OSError:
        return  # still works from inside the AppImage
    for fd in os.listdir("/proc/self/fd"):  # the AppImage stays mounted while anyone holds the pipe it passed us
        try:
            if int(fd) > 2:
                os.set_inheritable(int(fd), False)
        except OSError:
            pass  # listdir's own, already closed
    os.execv(sys.executable, [sys.executable, str(copy), "--background"])


def run_background():
    """The dial without a window. Loads no GTK, so it stays small."""
    lock = claim()
    if not lock:
        return 0  # already running
    settings, popup = load_settings(), Popup()

    def on_dial(game, chat):
        values = dict(zip(CHANNELS, (game, chat)))
        set_levels(settings, values)
        if settings["popup"]:
            muted = {key: is_muted(settings["targets"][key]) for key in CHANNELS}
            popup.show(values, muted, settings["colors"])

    watch_dial(lambda *_: None, on_dial)


def set_levels(settings, values):
    for key, pct in values.items():
        set_volume(settings["targets"][key], pct)


def rgb(color):
    return tuple(int(color[i:i + 2], 16) / 255 for i in (1, 3, 5))


# ---- window ------------------------------------------------------------------

LEAN = BACKGROUND and not load_settings()["instant"]  # run without GTK
# software drawing: this small window is on screen sooner than a GPU renderer starts, in a third less memory
os.environ.setdefault("GSK_RENDERER", "cairo")
try:
    if LEAN or "--popup" in sys.argv:
        raise ImportError("not needed")
    import gi

    gi.require_version("Gtk", "4.0")
    gi.require_version("Adw", "1")
    gi.require_foreign("cairo")
    from gi.repository import Adw, Gdk, Gio, GLib, Gtk

    assert hasattr(Adw, "PreferencesDialog")  # libadwaita 1.5+
except (ImportError, ValueError, AssertionError) as e:
    Gtk = None
    MISSING = (f"Mixdial needs PyGObject, pycairo, GTK 4 and libadwaita 1.5+ ({e or 'libadwaita is too old'}).\n"
               "  Fedora:        sudo dnf install python3-gobject python3-cairo gtk4 libadwaita\n"
               "  Debian/Ubuntu: sudo apt install python3-gi python3-gi-cairo gir1.2-gtk-4.0 gir1.2-adw-1\n"
               "  Arch:          sudo pacman -S python-gobject python-cairo gtk4 libadwaita")

CSS = """
.dial-title { font-size: 2.1rem; font-weight: 800; letter-spacing: -0.02em; }
.pill { padding: 4px 14px; border-radius: 999px; background: alpha(currentColor, 0.08); font-weight: 600; }
.pill.ok { color: #2ee6a6; }
.pill.bad { color: #ffb454; }
"""
STATES = {"connected": ("●  USB connected", "ok"), "searching": ("○  No dial found  ·  software controls", "idle"),
          "denied": ("!  No permission to read the dial", "bad")}


def mix_label(game, chat):
    if game == chat:
        return "Balanced"
    return f"Game +{game - chat}" if game > chat else f"Chat +{chat - game}"


def split_balance(balance):
    """(game, chat) percentages for a balance of -100 (all game) to 100 (all chat)."""
    return 100 - max(balance, 0), 100 + min(balance, 0)


def bar(pct, width=20):
    filled = round(width * pct / 100)
    return "█" * filled + "░" * (width - filled)


def draw_dial(cr, cx, cy, r, line, values, muted, colors, track):
    """The dial from the logo. Pure cairo, so the window and the popup share it."""
    cr.set_line_width(line)
    cr.set_line_cap(1)  # round
    # game fills the left half upward, chat mirrors it on the right
    for key, start, sign in (("game_output", 100, 1), ("chat_output", 80, -1)):
        pct = values[key]
        arc = cr.arc if sign > 0 else cr.arc_negative
        cr.set_source_rgba(*track, 0.10)
        cr.new_sub_path()
        arc(cx, cy, r, math.radians(start), math.radians(start + sign * 160))
        cr.stroke()
        if pct:
            cr.set_source_rgba(*rgb(colors[key]), 0.25 if muted[key] else 1)
            cr.new_sub_path()
            arc(cx, cy, r, math.radians(start), math.radians(start + sign * 160 * pct / 100))
            cr.stroke()
    # the knob; its pointer leans toward the louder side
    knob = r * 0.49
    cr.set_source_rgb(*rgb("#f4f5fb"))
    cr.arc(cx, cy, knob, 0, math.tau)
    cr.fill()
    angle = math.radians(-90 + (values["chat_output"] - values["game_output"]) * 1.35)
    cr.set_source_rgb(*rgb("#171a27"))
    cr.set_line_width(knob * 0.32)
    cr.move_to(cx, cy)
    cr.line_to(cx + knob * 0.79 * math.cos(angle), cy + knob * 0.79 * math.sin(angle))
    cr.stroke()


# ---- popup -------------------------------------------------------------------

POPUP_SIZE = (380, 124)
POPUP_MS = 1800
POPUP_LINGER = 60  # seconds the hidden popup process stays ready for the next turn


def draw_popup(cr, state):
    """A dark card with the dial, the balance and both levels."""
    w, h = POPUP_SIZE
    values, muted, colors = state["values"], state["muted"], state["colors"]
    white = rgb("#f2f3fa")
    radius = 26
    for i, (x, y) in enumerate(((w - radius, radius), (w - radius, h - radius), (radius, h - radius), (radius, radius))):
        cr.arc(x, y, radius - 1, math.radians(90 * i - 90), math.radians(90 * i))
    cr.close_path()
    cr.set_source_rgba(*rgb("#141621"), 0.96)
    cr.fill_preserve()
    cr.set_source_rgb(*rgb("#252838"))
    cr.set_line_width(1.5)
    cr.stroke()
    draw_dial(cr, 64, h / 2, 38, 8, values, muted, colors, white)

    def text(x, y, label, size, color, right=False):
        cr.select_font_face("sans-serif", 0, 1)  # upright, bold
        cr.set_font_size(size)
        cr.set_source_rgb(*color)
        cr.move_to(x - cr.text_extents(label)[4] if right else x, y)
        cr.show_text(label)

    left, right = 126, w - 24
    text(left, 42, mix_label(values["game_output"], values["chat_output"]), 23, white)
    cr.set_line_width(6)
    cr.set_line_cap(1)
    for y, (key, label) in zip((68, 94), CHANNELS.items()):
        color = rgb(colors[key])
        text(left, y + 5, label, 13, color)
        text(right, y + 5, "muted" if muted[key] else f"{values[key]}%", 13, color, right=True)
        start, end = left + 50, right - 56
        for pct, alpha in ((100, 0.10), (values[key], 0.25 if muted[key] else 1)):
            if pct:
                cr.set_source_rgba(*(white if alpha == 0.10 else color), alpha)
                cr.move_to(start, y)
                cr.line_to(start + (end - start) * pct / 100, y)
                cr.stroke()


class Popup:
    """The on-screen popup: a helper process that starts on the first turn and leaves when the dial rests."""
    process = None

    def show(self, values, muted, colors):
        line = json.dumps({"values": values, "muted": muted, "colors": colors}).encode() + b"\n"
        for _ in range(2):  # it may be leaving right now
            if self.process and self.process.poll():
                return  # it cannot run here
            if not self.process or self.process.returncode == 0:
                self.process = subprocess.Popen([sys.executable, str(Path(__file__).resolve()), "--popup"],
                                                stdin=subprocess.PIPE, env={**os.environ, "GDK_BACKEND": "x11"})
            try:
                os.write(self.process.stdin.fileno(), line)
                return
            except OSError:
                self.stop()

    def stop(self):
        if self.process:
            self.process.kill()
            self.process.wait()
            self.process = None


def gtk_popup():
    """(show, hide) for a window over everything else.

    GTK 3 through X11/XWayland, because GTK 4 and plain Wayland windows cannot place themselves over a game.
    """
    import cairo
    import gi
    gi.require_version("Gdk", "3.0")
    gi.require_version("Gtk", "3.0")
    gi.require_foreign("cairo")
    from gi.repository import Gdk, Gtk
    if not Gtk.init_check([])[0]:
        raise ValueError("no X display")
    win = Gtk.Window(type=Gtk.WindowType.POPUP, app_paintable=True, title="Mixdial")
    win.set_default_size(*POPUP_SIZE)
    win.set_visual(win.get_screen().get_rgba_visual() or win.get_screen().get_system_visual())
    state = {}

    def draw(_, cr):
        cr.set_operator(cairo.OPERATOR_CLEAR)
        cr.paint()
        cr.set_operator(cairo.OPERATOR_OVER)
        if state:
            draw_popup(cr, state)
        return True

    def show(new):
        state.update(new)
        display = Gdk.Display.get_default()
        area = (display.get_primary_monitor() or display.get_monitor(0)).get_geometry()
        win.move(area.x + (area.width - POPUP_SIZE[0]) // 2, area.y + area.height - POPUP_SIZE[1] - area.height // 10)
        win.show()
        win.queue_draw()

    win.connect("draw", draw)
    win.realize()
    win.input_shape_combine_region(cairo.Region())  # clicks go to whatever is underneath
    return show, win.hide


def plain_popup():
    """(show, hide) as a desktop notification, where there is no GTK 3 or no X display."""
    from gi.repository import Gio, GLib
    bus = Gio.bus_get_sync(Gio.BusType.SESSION)
    shown = 0

    def call(method, args):
        return bus.call_sync("org.freedesktop.Notifications", "/org/freedesktop/Notifications",
                             "org.freedesktop.Notifications", method, args, None, 0, 1000)

    def show(state):
        nonlocal shown
        game, chat = (state["values"][key] for key in CHANNELS)
        shown = call("Notify", GLib.Variant("(susssasa{sv}i)", (
            "Mixdial", shown, "audio-headphones", f"ChatMix · {mix_label(game, chat)}",
            f"Game  {bar(game)} {game:3d}%\nChat  {bar(chat)} {chat:3d}%", [],
            {"urgency": GLib.Variant("y", 2)}, POPUP_MS)))[0]  # urgent shows over fullscreen games

    def hide():
        nonlocal shown
        call("CloseNotification", GLib.Variant("(u)", (shown,)))
        shown = 0

    return show, hide


def run_popup():
    """Separate process: shows each JSON state read from stdin, exits when the app does or after a quiet minute."""
    try:
        from gi.repository import GLib
    except ImportError:
        return 1
    try:
        show, hide = gtk_popup()
    except (ImportError, ValueError):
        try:
            show, hide = plain_popup()
        except GLib.Error:
            return 1
    loop = GLib.MainLoop()
    pending, timer = b"", 0

    def rest():
        nonlocal timer
        hide()
        timer = GLib.timeout_add_seconds(POPUP_LINGER, loop.quit)
        return False

    def on_input(*_):
        nonlocal pending, timer
        data = os.read(0, 65536)
        if not data:
            loop.quit()
            return False
        *lines, pending = (pending + data).split(b"\n")
        if lines:
            show(json.loads(lines[-1]))  # only the newest state matters
            if timer:
                GLib.source_remove(timer)
            timer = GLib.timeout_add(POPUP_MS, rest)
        return True

    GLib.io_add_watch(0, GLib.PRIORITY_DEFAULT, GLib.IOCondition.IN | GLib.IOCondition.HUP, on_input)
    loop.run()
    return 0


if Gtk:
    class Window(Adw.ApplicationWindow):
        def __init__(self, app):
            super().__init__(application=app, title="Mixdial", default_width=460, default_height=860)
            self.settings = app.settings
            self.values = {key: 100 for key in CHANNELS}
            self.muted = {key: False for key in CHANNELS}
            self.sliders, self.mutes, self.pickers, self.color_buttons, self.titles = {}, {}, {}, {}, {}
            self.sinks = []  # names in the order the dropdowns show them

            css = Gtk.CssProvider()
            css.load_from_string(CSS)
            self.color_css = Gtk.CssProvider()
            for provider in (css, self.color_css):
                Gtk.StyleContext.add_provider_for_display(
                    self.get_display(), provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION)

            menu = Gio.Menu()
            for label, action in (("Preferences", "preferences"), ("Export settings…", "export"),
                                  ("Import settings…", "import"), ("Add to application menu", "install"),
                                  ("Website", "website"), ("About Mixdial", "about"), ("Quit", "quit")):
                menu.append(label, f"app.{action}")
            header = Adw.HeaderBar()
            header.pack_end(Gtk.MenuButton(icon_name="open-menu-symbolic", menu_model=menu, primary=True))

            self.banner = Adw.Banner(title="Your user can't read the headset yet", button_label="Copy fix command")
            self.banner.connect("button-clicked", self.copy_fix)

            self.dial = Gtk.DrawingArea(content_width=280, content_height=270)
            self.dial.set_draw_func(self.draw)
            self.dial.update_property([Gtk.AccessibleProperty.LABEL], ["Game and chat balance"])

            self.mix = Gtk.Label(css_classes=["dial-title"])
            self.levels = Gtk.Label(use_markup=True, css_classes=["heading"])
            readout = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
            readout.append(self.mix)
            readout.append(self.levels)
            self.pill = Gtk.Label(halign=Gtk.Align.CENTER, css_classes=["pill"])

            mixer = Adw.PreferencesGroup(title="Mixer", description="Turn the dial, or drag a slider")
            mixer.add(self.balance_row())
            for key, label in CHANNELS.items():
                mixer.add(self.channel_row(key, label))

            body = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=18,
                           margin_start=16, margin_end=16, margin_bottom=24)
            for w in (self.dial, readout, self.pill, mixer):
                body.append(w)

            view = Adw.ToolbarView()
            view.add_top_bar(header)
            view.add_top_bar(self.banner)
            view.set_content(Gtk.ScrolledWindow(hscrollbar_policy=Gtk.PolicyType.NEVER,
                                                child=Adw.Clamp(maximum_size=480, child=body)))
            self.toasts = Adw.ToastOverlay(child=view)
            self.set_content(self.toasts)

            self.connect("close-request", self.on_close)
            self.connect("notify::is-active", lambda *_: self.is_active() and self.refresh())
            self.apply_settings()
            self.set_state("searching")

        def balance_row(self):
            scale = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, -100, 100, 1)
            scale.set_has_origin(False)  # a balance has no filled side
            scale.update_property([Gtk.AccessibleProperty.LABEL], ["Game and chat balance"])
            for value, text in ((-100, "Game"), (0, "Balanced"), (100, "Chat")):
                scale.add_mark(value, Gtk.PositionType.BOTTOM, text)
            self.balance = (scale, scale.connect("value-changed", self.on_balance))
            box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, margin_start=14, margin_end=14,
                          margin_top=10, margin_bottom=4)
            box.append(Gtk.Label(label="Balance", xalign=0, css_classes=["heading"]))
            box.append(scale)
            return Adw.PreferencesRow(child=box, activatable=False)

        def on_balance(self, scale):
            self.values.update(zip(CHANNELS, split_balance(int(scale.get_value()))))
            set_levels(self.settings, self.values)
            self.sync()

        def channel_row(self, key, label):
            title = Gtk.Label(label=label, width_chars=5, xalign=0, css_classes=["heading"])
            picker = Gtk.DropDown(hexpand=True, tooltip_text=f"Output the {label} slider controls")
            picker.update_property([Gtk.AccessibleProperty.LABEL], [f"{label} output"])
            picker_handler = picker.connect("notify::selected", self.on_target, key)
            color = Gtk.ColorDialogButton(dialog=Gtk.ColorDialog(with_alpha=False), tooltip_text=f"{label} color")
            color_handler = color.connect("notify::rgba", self.on_color, key)
            mute = Gtk.ToggleButton(tooltip_text=f"Mute {label}")
            mute.update_property([Gtk.AccessibleProperty.LABEL], [f"Mute {label}"])
            mute_handler = mute.connect("toggled", self.on_mute, key)
            scale = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, 0, 100, 1)
            scale.add_css_class(label.lower())
            scale.update_property([Gtk.AccessibleProperty.LABEL], [f"{label} volume"])
            for preset in PRESETS:  # GTK snaps to these; arrow keys give single steps
                scale.add_mark(preset, Gtk.PositionType.BOTTOM, str(preset))
            handler = scale.connect("value-changed", self.on_slider, key)

            top = Gtk.Box(spacing=8)
            for w in (title, picker, color, mute):
                top.append(w)
            box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4,
                          margin_start=14, margin_end=14, margin_top=10, margin_bottom=4)
            box.append(top)
            box.append(scale)
            self.titles[key] = title
            self.sliders[key] = (scale, handler)
            self.mutes[key] = (mute, mute_handler)
            self.pickers[key] = (picker, picker_handler)
            self.color_buttons[key] = (color, color_handler)
            return Adw.PreferencesRow(child=box, activatable=False)

        def target(self, key):
            return self.settings["targets"][key]

        def save(self, key, value):
            self.settings[key] = value
            save_settings(self.settings)

        def option_rows(self):
            group = Adw.PreferencesGroup()
            for title, subtitle, active, apply in (
                    ("On-screen popup", "Show the balance when you turn the dial",
                     self.settings["popup"], lambda on: self.save("popup", on)),
                    ("Keep running when closed", "The dial keeps working with the window shut",
                     self.settings["background"], lambda on: self.save("background", on)),
                    ("Open instantly", "Keeps the closed window in memory, about 120 MB",
                     self.settings["instant"], lambda on: self.save("instant", on)),
                    ("Start at login", "Starts hidden, in the background", AUTOSTART.exists(), set_autostart)):
                row = Adw.SwitchRow(title=title, subtitle=subtitle, active=active)
                row.connect("notify::active", lambda r, _, apply=apply: apply(r.get_active()))
                group.add(row)
            return group

        def preferences(self, first_run=False):
            page = Adw.PreferencesPage()
            group = self.option_rows()
            page.add(group)
            dialog = Adw.PreferencesDialog(title="Welcome to Mixdial" if first_run else "Preferences",
                                           search_enabled=False, content_width=440,
                                           content_height=530 if first_run else 390)
            if first_run:
                group.set_description("Pick how Mixdial should behave. You can change these later in the menu.")
                done = Gtk.Button(label="Done", halign=Gtk.Align.CENTER, css_classes=["pill", "suggested-action"])
                done.connect("clicked", lambda _: dialog.close())
                last = Adw.PreferencesGroup()
                last.add(done)
                page.add(last)
                dialog.connect("closed", lambda _: self.save("setup_done", True))
            dialog.add(page)
            dialog.present(self)

        def apply_settings(self):
            """Push self.settings into the colors, dropdowns and sliders."""
            colors = self.settings["colors"]
            self.color_css.load_from_string("".join(
                f"scale.{label.lower()} highlight {{ background: {colors[key]}; }}"
                for key, label in CHANNELS.items()))
            for key, (button, handler) in self.color_buttons.items():
                value = Gdk.RGBA()
                value.parse(colors[key])
                button.handler_block(handler)
                button.set_rgba(value)
                button.handler_unblock(handler)
            self.refresh()

        def fill_pickers(self, sinks):
            for key in CHANNELS:  # keep a saved output selectable while it is unplugged
                sinks.setdefault(self.target(key), f"{self.target(key)} (not connected)")
            self.sinks = list(sinks)
            for key, (picker, handler) in self.pickers.items():
                picker.handler_block(handler)
                model = picker.get_model()
                shown = [model.get_string(i) for i in range(model.get_n_items())] if model else []
                if shown != list(sinks.values()):
                    picker.set_model(Gtk.StringList.new(list(sinks.values())))
                picker.set_selected(self.sinks.index(self.target(key)))
                picker.handler_unblock(handler)

        def on_target(self, picker, _, key):
            index = picker.get_selected()
            if index >= len(self.sinks):
                return
            new, old = self.sinks[index], self.target(key)
            if new == old:
                return
            if self.muted[key]:
                set_mute(old, False)  # do not leave an output muted that no button shows
            for other in CHANNELS:  # two sliders on one output would fight, so swap
                if other != key and self.target(other) == new:
                    self.settings["targets"][other] = old
            self.settings["targets"][key] = new
            save_settings(self.settings)
            self.refresh()

        def on_color(self, button, _, key):
            c = button.get_rgba()
            self.settings["colors"][key] = "#" + "".join(f"{round(v * 255):02x}" for v in (c.red, c.green, c.blue))
            save_settings(self.settings)
            self.apply_settings()

        def on_mute(self, button, key):
            self.muted[key] = button.get_active()
            set_mute(self.target(key), self.muted[key])
            self.sync()

        def export_settings(self):
            def done(dialog, result):
                try:
                    path = dialog.save_finish(result).get_path()
                    Path(path).write_text(json.dumps({**self.settings, "autostart": AUTOSTART.exists()}, indent=2))
                    text = "Settings exported"
                except GLib.Error:
                    return  # cancelled
                except (OSError, TypeError) as e:
                    text = f"Export failed: {e}"
                self.toasts.add_toast(Adw.Toast(title=text))

            Gtk.FileDialog(initial_name="mixdial-settings.json").save(self, None, done)

        def import_settings(self):
            def done(dialog, result):
                try:
                    raw = json.loads(Path(dialog.open_finish(result).get_path()).read_text())
                    if not isinstance(raw, dict) or not {"popup", "colors", "targets"} & raw.keys():
                        raise ValueError("not a Mixdial settings file")
                except GLib.Error:
                    return  # cancelled
                except (OSError, TypeError, ValueError) as e:
                    self.toasts.add_toast(Adw.Toast(title=f"Import failed: {e}"))
                    return
                self.settings.update(clean_settings(raw), setup_done=True)
                save_settings(self.settings)
                if isinstance(raw.get("autostart"), bool):
                    set_autostart(raw["autostart"])
                self.apply_settings()
                self.toasts.add_toast(Adw.Toast(title="Settings imported"))

            Gtk.FileDialog().open(self, None, done)

        def on_close(self, _):
            if self.settings["background"] and self.settings["instant"]:
                self.set_visible(False)
                return True
            app = self.get_application()
            app.stay = self.settings["background"] and not DEMO
            app.quit()
            return False

        def copy_fix(self, _):
            self.get_clipboard().set(UDEV_FIX)
            self.toasts.add_toast(Adw.Toast(title="Copied. Paste it into a terminal."))

        def set_state(self, state, name=""):
            text, cls = STATES[state]
            self.pill.set_label(f"{text}  ·  {name}" if name else text)
            self.pill.set_css_classes(["pill", cls])
            self.banner.set_revealed(state == "denied")
            self.refresh()

        def refresh(self):
            sinks = list_sinks()
            self.fill_pickers({name: sink[0] for name, sink in sinks.items()})
            for key in CHANNELS:
                _, pct, muted = sinks.get(self.target(key), ("", None, False))
                if pct is not None:
                    self.values[key] = min(pct, 100)
                if not DEMO:
                    self.muted[key] = muted
            self.sync()

        def sync(self):
            """Show self.values and self.muted without writing them back to the audio server."""
            colors = self.settings["colors"]
            scale, handler = self.balance
            scale.handler_block(handler)
            scale.set_value(self.values["chat_output"] - self.values["game_output"])
            scale.handler_unblock(handler)
            for key, (scale, handler) in self.sliders.items():
                scale.handler_block(handler)
                scale.set_value(self.values[key])
                scale.handler_unblock(handler)
                button, mute_handler = self.mutes[key]
                button.handler_block(mute_handler)
                button.set_active(self.muted[key])
                button.set_icon_name("audio-volume-muted-symbolic" if self.muted[key] else "audio-volume-high-symbolic")
                button.handler_unblock(mute_handler)
            self.mix.set_label(mix_label(self.values["game_output"], self.values["chat_output"]))
            self.levels.set_label("    ".join(
                f'<span color="{colors[key]}">{label} {"muted" if self.muted[key] else f"{self.values[key]}%"}</span>'
                for key, label in CHANNELS.items()))
            self.dial.queue_draw()

        def on_slider(self, scale, key):
            self.values[key] = int(scale.get_value())
            set_volume(self.target(key), self.values[key])
            self.sync()

        def draw(self, area, cr, w, h):
            fg = area.get_color()
            draw_dial(cr, w / 2, h / 2, min(w, h) / 2 - 18, 18, self.values, self.muted, self.settings["colors"],
                      (fg.red, fg.green, fg.blue))


    class App(Adw.Application):
        def __init__(self):
            super().__init__(application_id=APP_ID,
                             flags=Gio.ApplicationFlags.NON_UNIQUE if DEMO else Gio.ApplicationFlags.DEFAULT_FLAGS)
            self.settings = load_settings()
            self.win = None
            self.popup = Popup()
            self.stay = False  # carry on without a window after this one closes

        def do_startup(self):
            Adw.Application.do_startup(self)
            self.lock = None if DEMO else claim(take_over=True)  # the background process hands over to the window
            GLib.set_application_name("Mixdial")  # the name on notifications
            Adw.StyleManager.get_default().set_color_scheme(Adw.ColorScheme.PREFER_DARK)
            icons = Gtk.IconTheme.get_for_display(Gdk.Display.get_default())
            for folder in (HERE, HERE / "data"):  # AppImage root, or a git checkout
                icons.add_search_path(str(folder))
            Gtk.Window.set_default_icon_name(APP_ID)
            for name, run in (("quit", self.quit), ("install", self.install), ("about", self.about),
                              ("preferences", lambda: self.win.preferences()),
                              ("export", lambda: self.win.export_settings()),
                              ("import", lambda: self.win.import_settings()),
                              ("website", lambda: Gtk.UriLauncher(uri=SITE).launch(self.win, None, None))):
                action = Gio.SimpleAction.new(name, None)
                action.connect("activate", lambda *_, run=run: run())
                self.add_action(action)
            self.set_accels_for_action("app.quit", ["<Control>q"])

        def do_activate(self):
            if self.win:
                self.win.present()
                return
            self.win = Window(self)
            if BACKGROUND:
                self.win.realize()  # ready to show
            else:
                self.win.present()
                if not self.settings["setup_done"]:
                    self.win.preferences(first_run=True)
            if AUTOSTART.exists() and not DEMO:  # the AppImage may have moved since the last launch
                write_launcher(AUTOSTART, f"{launch_command()} --background")
            if DEMO:
                self.win.set_state("connected", "Arctis Nova 7")
                self.show_dial(100, 62)
            else:
                threading.Thread(target=watch_dial, daemon=True, args=(
                    lambda *a: GLib.idle_add(self.on_state, *a), self.on_dial)).start()
            if SHOT:
                GLib.timeout_add_seconds(2, self.shoot)

        def on_state(self, state, name=""):
            self.win.set_state(state, name)

        def on_dial(self, game, chat):
            """Runs in the dial's thread, so a busy window never delays the sound."""
            set_levels(self.settings, {"game_output": game, "chat_output": chat})
            GLib.idle_add(self.show_dial, game, chat)

        def show_dial(self, game, chat):
            self.win.values.update(game_output=game, chat_output=chat)
            self.win.sync()
            if self.settings["popup"] and not DEMO:
                self.popup.show(self.win.values, self.win.muted, self.settings["colors"])

        def install(self):
            write_launcher(MENU, launch_command())
            self.win.toasts.add_toast(Adw.Toast(title="Added to your application menu"))

        def about(self):
            Adw.AboutDialog(application_name="Mixdial", application_icon=APP_ID, version=VERSION,
                            developer_name="Haloman363", license_type=Gtk.License.MIT_X11, website=SITE,
                            comments="Not affiliated with SteelSeries.").present(self.win)

        def shoot(self):
            snap = Gtk.Snapshot()
            Gtk.WidgetPaintable.new(self.win).snapshot(snap, self.win.get_width(), self.win.get_height())
            self.win.get_native().get_renderer().render_texture(snap.to_node(), None).save_to_png(SHOT)
            self.quit()


SHOT = sys.argv[sys.argv.index("--shot") + 1] if "--shot" in sys.argv else None  # --shot out.png

if __name__ == "__main__":
    if "--popup" in sys.argv:
        sys.exit(run_popup())
    if LEAN:
        leave_appimage()
        sys.exit(run_background())
    if not Gtk:
        sys.exit(MISSING)
    if BACKGROUND:
        lock = claim()
        if not lock:
            sys.exit(0)  # already running
        lock.close()  # App claims it again
    app = App()
    code = app.run(sys.argv[:1])
    if app.stay:  # become the small background process
        app.popup.stop()
        os.execv(sys.executable, [sys.executable, str(Path(__file__).resolve()), "--background"])
    sys.exit(code)
