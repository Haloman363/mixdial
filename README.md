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

It is one file with nothing to install next to it. It needs glibc 2.39 or newer (Ubuntu 24.04+, Debian 13+, Fedora 40+, Bazzite, Arch), fontconfig, and PipeWire or PulseAudio. Exporting and importing settings uses `kdialog` or `zenity`, which KDE and GNOME ship.

## Use

1. In your game, or the system sound settings, send game audio to **Game**.
2. In Discord (or other voice chat), set the output device to **Chat**.
3. Turn the dial, or drag the **Balance** slider.

Each slider can control any output (pick it from the dropdown), has its own color and mute button, and snaps to ticks at 0, 25, 50, 75 and 100. Arrow keys move it 1% at a time.

Options are asked on first launch and then live under the menu's **Preferences**. The same menu exports and imports your settings.

Mixdial creates the two outputs if you don't already have them. They play through the Arctis when it is plugged in, and through your default output when it isn't. Turn on **Start at login** (in Preferences) to have it running all the time. With the window closed, only a small background process is left (under 3 MB of memory, and no CPU until you turn the dial).

If it says it has no permission to read the dial, press **Copy fix command** and run it in a terminal. It adds a udev rule.

## Supported hardware

- **Any headset or speakers:** the Game and Chat outputs, sliders, balance and mute are software only.
- **Hardware dial:** confirmed on the Arctis Nova 7, USB ID `1038:22a1`. Other variants are untested; open an issue with your `lsusb` line.

## Develop

```bash
cargo run -- --demo     # no headset needed, never touches audio
cargo test              # MIXDIAL_TEST_SERVER=1 adds tests that change the running audio server
./build-appimage.sh     # needs appimagetool
```

`cargo build --profile quick` skips the slow link-time optimisation. To try the dial without a headset, make a pipe (`mkfifo dial`), start Mixdial with `MIXDIAL_DEVICE=dial`, and write reports to it: `printf '\x45\x64\x28' > dial` is game 100, chat 40.

| File | What it does |
|------|--------------|
| `src/pulse.rs` | Talks to PipeWire or PulseAudio over its socket, without libpulse |
| `src/dial.rs` | Reads the dial, keeps the Game and Chat outputs alive |
| `src/popup.rs`, `src/paint.rs` | The on-screen popup and the dial's drawing |
| `src/ui.rs`, `ui/main.slint` | The window |
| `src/bin/mixdial-background.rs` | The small program that stays when the window closes |
| `src/instance.rs` | One Mixdial at a time, window and background process |

Pushing a `v*` tag builds the AppImage and publishes a release.

MIT licensed. The window is built with [Slint](https://slint.dev) under its royalty-free license; the popup uses Noto Sans ([OFL](https://openfontlicense.org)). Not affiliated with or endorsed by SteelSeries.
