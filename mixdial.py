#!/usr/bin/env python3
"""Mixdial: the SteelSeries Arctis Nova 7 ChatMix dial on Linux.

GUI: ./mixdial.py    Start hidden: ./mixdial.py --background    Try without a headset: ./mixdial.py --demo

Protocol (USB interface 5, confirmed on VID:PID 1038:22A1): each report is
[0x45, game_0_100, chat_0_100, ...padding].
"""
import json
import os
import re
import select
import subprocess
import sys
import threading
import time
from pathlib import Path

VERSION = "0.1.0"
if "--version" in sys.argv:
    print(f"Mixdial {VERSION}")
    sys.exit(0)

APP_ID = "io.github.haloman363.Mixdial"
SITE = "https://mixdial.haloman.meme"
VENDOR_PRODUCT = "1038:22A1"
CHANNELS = {"game_output": "Game", "chat_output": "Chat"}
HEADSET_MATCH = "Arctis_Nova_7"
UDEV_FIX = ("echo 'KERNEL==\"hidraw*\", ATTRS{idVendor}==\"1038\", ATTRS{idProduct}==\"22a1\", TAG+=\"uaccess\"' "
            "| sudo tee /etc/udev/rules.d/70-mixdial.rules && sudo udevadm control --reload && sudo udevadm trigger")
DEMO = "--demo" in sys.argv  # fake dial values; never touches audio or the device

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


def pactl(*args):
    if DEMO:
        return ""
    try:
        return subprocess.run(["pactl", *args], capture_output=True, text=True, timeout=5,
                              env={**os.environ, "LC_ALL": "C"}).stdout
    except (OSError, subprocess.TimeoutExpired):
        return ""


def parse_volume(text):
    m = re.search(r"(\d+)%", text)
    return int(m.group(1)) if m else None


def get_volume(sink):
    return parse_volume(pactl("get-sink-volume", sink))


def set_volume(sink, pct):
    pactl("set-sink-volume", sink, f"{pct}%")


def plan_modules(sinks, modules, headset):
    """pactl load-module argument lists needed so both channels exist and reach the headset.

    Sinks somebody else set up (a PipeWire config, say) are left alone.
    """
    plan = []
    for sink, label in CHANNELS.items():
        ours = f"sink_name={sink} " in modules
        if sink not in sinks:
            plan.append(["module-null-sink", f"sink_name={sink}", f"sink_properties=device.description={label}"])
            ours = True
        if ours and headset and f"source={sink}.monitor " not in modules:
            plan.append(["module-loopback", f"source={sink}.monitor", f"sink={headset}",
                         "latency_msec=20", "sink_dont_move=true", "source_dont_move=true"])
    return plan


def ensure_channels():
    sinks = [line.split("\t")[1] for line in pactl("list", "short", "sinks").splitlines() if "\t" in line]
    modules = pactl("list", "short", "modules").replace("\t", " ").replace("\n", " \n") + " "
    headset = next((s for s in sinks if HEADSET_MATCH in s), None)
    for args in plan_modules(sinks, modules, headset):
        pactl("load-module", *args)


def watch_dial(on_state, on_dial):
    """Blocking loop: report connection state and every dial change."""
    while True:
        path = find_hidraw()
        if not path:
            on_state("searching")
            time.sleep(3)
            continue
        try:
            fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
        except PermissionError:
            on_state("denied")
            time.sleep(3)
            continue
        except OSError:
            time.sleep(2)
            continue
        try:
            ensure_channels()
            on_state("connected")
            last = None
            while True:
                if not select.select([fd], [], [], 1.0)[0]:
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
    return ("[Desktop Entry]\nType=Application\nName=Mixdial\nComment=Game / chat balance for your headset dial\n"
            f"Exec={command}\nIcon={APP_ID}\nCategories=AudioVideo;Audio;\nTerminal=false\n")


def write_launcher(path, command):
    icon = DATA / "icons/hicolor/scalable/apps" / f"{APP_ID}.svg"
    for p in (path, icon):
        p.parent.mkdir(parents=True, exist_ok=True)
    icon.write_bytes((HERE / f"{APP_ID}.svg" if (HERE / f"{APP_ID}.svg").exists()
                      else HERE / "data" / f"{APP_ID}.svg").read_bytes())
    path.write_text(desktop_entry(command))


def load_settings():
    base = {"popup": True, "background": True}
    try:
        base.update(json.loads(SETTINGS.read_text()))
    except (OSError, ValueError):
        pass
    return base


# ---- window ------------------------------------------------------------------

try:
    import gi

    gi.require_version("Gtk", "4.0")
    gi.require_version("Adw", "1")
    gi.require_foreign("cairo")
    from gi.repository import Adw, Gdk, Gio,GLib, Gtk, Pango, PangoCairo

    assert hasattr(Adw, "ToolbarView")  # libadwaita 1.4+
except (ImportError, ValueError, AssertionError) as e:
    Gtk = None
    MISSING = (f"Mixdial needs PyGObject, pycairo, GTK 4 and libadwaita 1.4+ ({e or 'libadwaita is too old'}).\n"
               "  Fedora:        sudo dnf install python3-gobject python3-cairo gtk4 libadwaita\n"
               "  Debian/Ubuntu: sudo apt install python3-gi python3-gi-cairo gir1.2-gtk-4.0 gir1.2-adw-1\n"
               "  Arch:          sudo pacman -S python-gobject python-cairo gtk4 libadwaita")

GAME_RGB, CHAT_RGB = (0.55, 0.42, 1.0), (0.18, 0.90, 0.65)
CSS = """
.dial-title { font-size: 2.1rem; font-weight: 800; letter-spacing: -0.02em; }
.pill { padding: 4px 14px; border-radius: 999px; background: alpha(currentColor, 0.08); font-weight: 600; }
.pill.ok { color: #2ee6a6; }
.pill.bad { color: #ffb454; }
scale.game highlight { background: #8c6bff; }
scale.chat highlight { background: #2ee6a6; }
"""
STATES = {"connected": ("●  Headset connected", "ok"), "searching": ("○  Looking for headset…", "bad"),
          "denied": ("!  No permission to read the dial", "bad")}


def mix_label(game, chat):
    if game == chat:
        return "Balanced"
    return f"Game +{game - chat}" if game > chat else f"Chat +{chat - game}"


def bar(pct, width=20):
    filled = round(width * pct / 100)
    return "█" * filled + "░" * (width - filled)


if Gtk:
    class Window(Adw.ApplicationWindow):
        def __init__(self, app):
            super().__init__(application=app, title="Mixdial", default_width=460, default_height=820)
            self.settings = app.settings
            self.values = {"game_output": 100, "chat_output": 100}
            self.sliders = {}

            css = Gtk.CssProvider()
            css.load_from_string(CSS)
            Gtk.StyleContext.add_provider_for_display(self.get_display(), css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION)

            menu = Gio.Menu()
            menu.append("Add to application menu", "app.install")
            menu.append("Website", "app.website")
            menu.append("About Mixdial", "app.about")
            menu.append("Quit", "app.quit")
            header = Adw.HeaderBar()
            header.pack_end(Gtk.MenuButton(icon_name="open-menu-symbolic", menu_model=menu, primary=True))

            self.banner = Adw.Banner(title="Your user can't read the headset yet", button_label="Copy fix command")
            self.banner.connect("button-clicked", self.copy_fix)

            self.dial = Gtk.DrawingArea(content_width=280, content_height=270)
            self.dial.set_draw_func(self.draw)
            self.dial.update_property([Gtk.AccessibleProperty.LABEL], ["Game and chat balance"])
            self.pill = Gtk.Label(halign=Gtk.Align.CENTER, css_classes=["pill"])

            mixer = Adw.PreferencesGroup(title="Mixer", description="Turn the dial, or drag a slider")
            for sink, label in CHANNELS.items():
                scale = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, 0, 100, 1)
                scale.set_hexpand(True)
                scale.add_css_class(label.lower())
                scale.update_property([Gtk.AccessibleProperty.LABEL], [f"{label} volume"])
                handler = scale.connect("value-changed", self.on_slider, sink)
                box = Gtk.Box(spacing=12, margin_start=14, margin_end=8, margin_top=4, margin_bottom=4)
                box.append(Gtk.Label(label=label, width_chars=5, xalign=0, css_classes=["heading"]))
                box.append(scale)
                mixer.add(Adw.PreferencesRow(child=box, activatable=False))
                self.sliders[sink] = (scale, handler)

            options = Adw.PreferencesGroup(title="Options")
            self.switch(options, "On-screen popup", "Show the balance when you turn the dial",
                        self.settings["popup"], lambda on: self.save("popup", on))
            self.switch(options, "Keep running when closed", "The dial keeps working with the window shut",
                        self.settings["background"], lambda on: self.save("background", on))
            self.switch(options, "Start at login", "Starts hidden, in the background",
                        AUTOSTART.exists(), self.set_autostart)

            body = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=18,
                           margin_start=16, margin_end=16, margin_bottom=24)
            for w in (self.dial, self.pill, mixer, options):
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
            self.set_state("searching")
            self.refresh()

        def switch(self, group, title, subtitle, active, apply):
            row = Adw.SwitchRow(title=title, subtitle=subtitle, active=active)
            row.connect("notify::active", lambda r, _: apply(r.get_active()))
            group.add(row)

        def save(self, key, value):
            self.settings[key] = value
            SETTINGS.parent.mkdir(parents=True, exist_ok=True)
            SETTINGS.write_text(json.dumps(self.settings))

        def set_autostart(self, on):
            if on:
                write_launcher(AUTOSTART, f"{launch_command()} --background")
            else:
                AUTOSTART.unlink(missing_ok=True)

        def on_close(self, _):
            if self.settings["background"]:
                self.set_visible(False)
                return True
            self.get_application().quit()
            return False

        def copy_fix(self, _):
            self.get_clipboard().set(UDEV_FIX)
            self.toasts.add_toast(Adw.Toast(title="Copied. Paste it into a terminal."))

        def set_state(self, state):
            text, cls = STATES[state]
            self.pill.set_label(text)
            self.pill.set_css_classes(["pill", cls])
            self.banner.set_revealed(state == "denied")
            if state == "connected":
                self.refresh()

        def refresh(self):
            for sink in CHANNELS:
                pct = get_volume(sink)
                if pct is not None:
                    self.values[sink] = min(pct, 100)
            self.sync()

        def sync(self):
            """Show self.values without writing them back to the audio server."""
            for sink, (scale, handler) in self.sliders.items():
                scale.handler_block(handler)
                scale.set_value(self.values[sink])
                scale.handler_unblock(handler)
            self.dial.queue_draw()

        def on_slider(self, scale, sink):
            self.values[sink] = int(scale.get_value())
            set_volume(sink, self.values[sink])
            self.dial.queue_draw()

        def draw(self, area, cr, w, h):
            game, chat = self.values["game_output"], self.values["chat_output"]
            fg = area.get_color()
            cx, cy, r = w / 2, h / 2, min(w, h) / 2 - 18
            rad = 3.14159265 / 180
            cr.set_line_width(18)
            cr.set_line_cap(1)  # round
            # game fills the left half upward, chat mirrors it on the right
            for pct, rgb, start, sign in ((game, GAME_RGB, 100, 1), (chat, CHAT_RGB, 80, -1)):
                arc = cr.arc if sign > 0 else cr.arc_negative
                cr.set_source_rgba(fg.red, fg.green, fg.blue, 0.10)
                cr.new_sub_path()
                arc(cx, cy, r, start * rad, (start + sign * 160) * rad)
                cr.stroke()
                if pct:
                    cr.set_source_rgb(*rgb)
                    cr.new_sub_path()
                    arc(cx, cy, r, start * rad, (start + sign * 160 * pct / 100) * rad)
                    cr.stroke()
            for text, font, y, rgba in (
                    (mix_label(game, chat), "Sans Bold 22", -14, (fg.red, fg.green, fg.blue, 1)),
                    (f"Game {game}%", "Sans Bold 13", 26, (*GAME_RGB, 1)),
                    (f"Chat {chat}%", "Sans Bold 13", 48, (*CHAT_RGB, 1))):
                layout = area.create_pango_layout(text)
                layout.set_font_description(Pango.FontDescription(font))
                tw, th = layout.get_pixel_size()
                cr.set_source_rgba(*rgba)
                cr.move_to(cx - tw / 2, cy + y - th / 2)
                PangoCairo.show_layout(cr, layout)


    class App(Adw.Application):
        def __init__(self):
            super().__init__(application_id=APP_ID,
                             flags=Gio.ApplicationFlags.NON_UNIQUE if DEMO else Gio.ApplicationFlags.DEFAULT_FLAGS)
            self.settings = load_settings()
            self.win = None
            self.popup_timer = 0

        def do_startup(self):
            Adw.Application.do_startup(self)
            Adw.StyleManager.get_default().set_color_scheme(Adw.ColorScheme.PREFER_DARK)
            icons = Gtk.IconTheme.get_for_display(Gdk.Display.get_default())
            for folder in (HERE, HERE / "data"):  # AppImage root, or a git checkout
                icons.add_search_path(str(folder))
            Gtk.Window.set_default_icon_name(APP_ID)
            for name, run in (("quit", self.quit), ("install", self.install), ("about", self.about),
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
            if "--background" not in sys.argv:
                self.win.present()
            if AUTOSTART.exists() and not DEMO:  # the AppImage may have moved since the last launch
                write_launcher(AUTOSTART, f"{launch_command()} --background")
            if DEMO:
                self.win.set_state("connected")
                self.on_dial(100, 62)
            else:
                threading.Thread(target=watch_dial, daemon=True, args=(
                    lambda s: GLib.idle_add(self.on_state, s),
                    lambda g, c: GLib.idle_add(self.on_dial, g, c))).start()
            if SHOT:
                GLib.timeout_add_seconds(2, self.shoot)

        def on_state(self, state):
            self.win.set_state(state)

        def on_dial(self, game, chat):
            set_volume("game_output", game)
            set_volume("chat_output", chat)
            self.win.values.update(game_output=game, chat_output=chat)
            self.win.sync()
            if self.settings["popup"] and not DEMO:
                self.popup(game, chat)

        def popup(self, game, chat):
            note = Gio.Notification.new(f"ChatMix · {mix_label(game, chat)}")
            note.set_body(f"Game  {bar(game)} {game:3d}%\nChat  {bar(chat)} {chat:3d}%")
            note.set_priority(Gio.NotificationPriority.URGENT)  # shows over fullscreen games
            note.set_icon(Gio.ThemedIcon.new("audio-headphones"))
            self.send_notification("mix", note)
            if self.popup_timer:
                GLib.source_remove(self.popup_timer)
            self.popup_timer = GLib.timeout_add(1800, self.close_popup)

        def close_popup(self):
            self.withdraw_notification("mix")
            self.popup_timer = 0
            return False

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
    if not Gtk:
        sys.exit(MISSING)
    sys.exit(App().run(sys.argv[:1]))
