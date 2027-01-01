#!/usr/bin/env bash
# Build dist/Mixdial-x86_64.AppImage. Needs cargo, and appimagetool on PATH (or $APPIMAGETOOL).
# It runs on systems with the glibc of the build machine or newer, so releases are built in CI.
set -euo pipefail
tool="${APPIMAGETOOL:-appimagetool}"
command -v "$tool" >/dev/null || { echo "appimagetool not found: https://github.com/AppImage/appimagetool/releases" >&2; exit 1; }
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
id=io.github.haloman363.Mixdial
dir="$(mktemp -d)"
trap 'rm -rf "$dir"' EXIT
chmod 755 "$dir"
mkdir -p "$here/dist"
cargo build --release --locked --manifest-path "$here/Cargo.toml"
bin="${CARGO_TARGET_DIR:-$here/target}/release"
cp "$bin/mixdial" "$dir/AppRun"
cp "$bin/mixdial-background" "$dir/"
cp "$here/data/$id.svg" "$here/data/$id.png" "$here/data/popup-font.LICENSE" "$dir/"
cat > "$dir/$id.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Mixdial
Comment=Balance game audio against voice chat
Exec=AppRun
Icon=$id
Categories=AudioVideo;Audio;
Terminal=false
X-AppImage-Version=$("$bin/mixdial" --version | awk '{print $NF}')
DESKTOP
# -u lets Gear Lever and AppImageUpdate find new releases; the .zsync lands in the current directory
cd "$here/dist"
ARCH=x86_64 "$tool" -u "gh-releases-zsync|Haloman363|mixdial|latest|Mixdial-x86_64.AppImage.zsync" \
    "$dir" Mixdial-x86_64.AppImage
