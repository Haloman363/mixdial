#!/usr/bin/env bash
# Build dist/Mixdial-x86_64.AppImage. Needs appimagetool on PATH (or $APPIMAGETOOL). Runs on the host's Python, GTK 4 and libadwaita.
# ponytail: GTK is not bundled; bundle it if distros without libadwaita 1.5 must be supported.
set -euo pipefail
tool="${APPIMAGETOOL:-appimagetool}"
command -v "$tool" >/dev/null || { echo "appimagetool not found: https://github.com/AppImage/appimagetool/releases" >&2; exit 1; }
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
id=io.github.haloman363.Mixdial
dir="$(mktemp -d)"
trap 'rm -rf "$dir"' EXIT
chmod 755 "$dir"
mkdir -p "$here/dist"
cp "$here/mixdial.py" "$here/data/$id.svg" "$here/data/$id.png" "$dir/"
cat > "$dir/AppRun" <<'RUN'
#!/bin/sh
# a Mixdial that already has a window can show it without starting Python; fails at once if there is none
if [ $# = 0 ]; then
    token="${XDG_ACTIVATION_TOKEN:-$DESKTOP_STARTUP_ID}"  # lets the window take focus
    if [ -n "$token" ]; then set -- 1 activation-token s "$token"; else set -- 0; fi
    busctl --user --auto-start=no call io.github.haloman363.Mixdial /io/github/haloman363/Mixdial \
        org.freedesktop.Application Activate 'a{sv}' "$@" >/dev/null 2>&1 && exit
    set --
fi
# /usr/bin/python3 on purpose: a brew or pyenv python has no PyGObject
exec /usr/bin/python3 "$APPDIR/mixdial.py" "$@"
RUN
chmod +x "$dir/AppRun"
cat > "$dir/$id.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Mixdial
Comment=Balance game audio against voice chat
Exec=AppRun
Icon=$id
Categories=AudioVideo;Audio;
Terminal=false
X-AppImage-Version=$(python3 "$here/mixdial.py" --version | awk '{print $NF}')
DESKTOP
# -u lets Gear Lever and AppImageUpdate find new releases; the .zsync lands in the current directory
cd "$here/dist"
ARCH=x86_64 "$tool" -u "gh-releases-zsync|Haloman363|mixdial|latest|Mixdial-x86_64.AppImage.zsync" \
    "$dir" Mixdial-x86_64.AppImage
