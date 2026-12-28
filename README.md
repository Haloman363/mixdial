<p align="center"><img src="docs/assets/icon.svg" width="96" alt="Mixdial icon"></p>
<h1 align="center">Mixdial</h1>
<p align="center"><b>Balance game audio against voice chat on Linux.</b><br>
Built for the ChatMix dial on the SteelSeries Arctis Nova 7. Works with any headset or speakers.<br>
<a href="https://mixdial.haloman.meme">Website</a> · <a href="https://github.com/Haloman363/mixdial/releases/latest">Download</a></p>
<p align="center"><img src="docs/assets/main.png" width="360" alt="Mixdial window showing the game and chat balance"></p>

## Install

Download `Mixdial-x86_64.AppImage` from the [latest release](https://github.com/Haloman363/mixdial/releases/latest), then:

```bash
chmod +x Mixdial-x86_64.AppImage
./Mixdial-x86_64.AppImage
```

It uses your system's Python, GTK 4, libadwaita 1.5+, PyGObject and pycairo, plus `libpulse` (it talks to PipeWire or PulseAudio).

| Distro | Dependencies |
|--------|--------------|
| Fedora (incl. Bazzite, Kinoite) | `sudo dnf install python3-gobject python3-cairo gtk4 libadwaita pulseaudio-libs` |
| Ubuntu 24.04+, Debian 13+ | `sudo apt install python3-gi python3-gi-cairo gir1.2-gtk-4.0 gir1.2-adw-1 libpulse0` |
| Arch | `sudo pacman -S python-gobject python-cairo gtk4 libadwaita libpulse` |

The on-screen popup also uses GTK 3 (`gtk3`, or `gir1.2-gtk-3.0` on Ubuntu and Debian). Without it you get a plain notification.

## Use

1. In your game, or the system sound settings, send game audio to **Game**.
2. In Discord (or other voice chat), set the output device to **Chat**.
3. Turn the dial, or drag the **Balance** slider.

Each slider can control any output (pick it from the dropdown), has its own color and mute button, and snaps to ticks at 0, 25, 50, 75 and 100. Arrow keys move it 1% at a time.

Options are asked on first launch and then live under the menu's **Preferences**. The same menu exports and imports your settings.

Mixdial creates the two outputs if you don't already have them. They play through the Arctis when it is plugged in, and through your default output when it isn't. Turn on **Start at login** (in Preferences) to have it running all the time. With the window closed it drops GTK and waits in a small background process. **Open instantly** (in Preferences) keeps the window loaded instead, for about 120 MB; quit Mixdial from its menu before updating the AppImage then.

If it says it has no permission to read the dial, press **Copy fix command** and run it in a terminal. It adds a udev rule.

## Supported hardware

- **Any headset or speakers:** the Game and Chat outputs, sliders, balance and mute are software only.
- **Hardware dial:** confirmed on the Arctis Nova 7, USB ID `1038:22a1`. Other variants are untested; open an issue with your `lsusb` line.

## Develop

```bash
./mixdial.py --demo                        # no headset needed, never touches audio
python3 -m unittest discover -s tests -v   # MIXDIAL_TEST_SERVER=1 adds a test that uses the running audio server
./build-appimage.sh                        # needs appimagetool
```

Pushing a `v*` tag builds the AppImage and publishes a release.

MIT licensed. Not affiliated with or endorsed by SteelSeries.
