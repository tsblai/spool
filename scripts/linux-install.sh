#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
/usr/bin/python3 -I -c "import mutagen" || { echo "Install python3-mutagen to edit Album tags." >&2; exit 1; }
/usr/bin/python3 -I - <<'PYGST' || { echo "Install the GStreamer packages listed in LINUX.md." >&2; exit 1; }
import gi
gi.require_version("Gst", "1.0")
from gi.repository import Gst
Gst.init(None)
for name in ("playbin", "autoaudiosink", "avdec_aac", "mpg123audiodec", "qtdemux"):
    if not Gst.ElementFactory.find(name):
        raise SystemExit("Missing GStreamer plugin " + name)
PYGST
for tool in /usr/bin/ffmpeg /usr/bin/ffprobe; do
    test -x "$tool" || { echo "Missing $tool. Install ffmpeg." >&2; exit 1; }
done
export SPOOL_LINUX_REVISION="$(git rev-parse HEAD)"
cargo build --locked -p yoto-desktop
cargo test --locked -p yoto-infra --test linux
cargo test --locked -p yoto-desktop podcast::
target=$(cargo metadata --locked --no-deps --format-version=1 | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
data=${XDG_DATA_HOME:-"$HOME/.local/share"}
mkdir -p "$HOME/.local/bin" "$data/applications" "$data/icons/hicolor/scalable/apps"
# Rename atomically so a running copy can finish using its original binary.
tmp=$(mktemp "$HOME/.local/bin/spool.XXXXXXXX")
trap 'rm -f "$tmp"' EXIT
install -m755 "$target/debug/yoto-desktop" "$tmp"
mv -f "$tmp" "$HOME/.local/bin/spool"
install -m644 assets/branding/app-icon.svg "$data/icons/hicolor/scalable/apps/spool.svg"
cat >"$data/applications/spool.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Spool
Comment=Prepare audio and manage Yoto playlists
Exec="$HOME/.local/bin/spool"
Icon=spool
StartupWMClass=spool
Keywords=Podcast;Yoto;Playlists;
Terminal=false
Categories=AudioVideo;Audio;
DESKTOP
mkdir -p "$data/icons/hicolor/1024x1024/apps"
install -m644 assets/branding/app-icon.png "$data/icons/hicolor/1024x1024/apps/spool.png"
if command -v desktop-file-validate >/dev/null; then
    desktop-file-validate "$data/applications/spool.desktop"
fi
if command -v gtk-update-icon-cache >/dev/null; then
    gtk-update-icon-cache -q -t -f "$data/icons/hicolor"
fi
if command -v update-desktop-database >/dev/null; then
    update-desktop-database "$data/applications"
fi
