#!/usr/bin/env bash
# Builds mps and installs it for the user who runs this: the program, a desktop entry and an icon in ~/.local, and
# core in ~/.config/mps/plugins. Core is a plugin like any other: once there's a plugins folder, it's left alone.
set -euo pipefail
cd "$(dirname "$0")/.."
bin=$HOME/.local/bin
share=${XDG_DATA_HOME:-$HOME/.local/share}
plugins=${XDG_CONFIG_HOME:-$HOME/.config}/mps/plugins

cargo build --release --locked

install -Dm755 target/release/mps "$bin/mps"
install -Dm644 packaging/mps.svg "$share/icons/hicolor/scalable/apps/mps.svg"
install -Dm644 packaging/mps.desktop "$share/applications/mps.desktop"
# (the full path: the desktop may not look in ~/.local/bin)
sed -i "s|^Exec=mps |Exec=$bin/mps |" "$share/applications/mps.desktop"
# (a cache of icons older than ours hides it from GTK apps; and Plasma remembers that there was none until it's told)
icons=$share/icons/hicolor
touch "$icons"
if [ -e "$icons/icon-theme.cache" ] && command -v gtk-update-icon-cache >/dev/null; then gtk-update-icon-cache -qtf "$icons" || true; fi
if command -v dbus-send >/dev/null; then dbus-send --session --type=signal /KIconLoader org.kde.KIconLoader.iconChanged int32:0 2>/dev/null || true; fi
if command -v update-desktop-database >/dev/null; then update-desktop-database -q "$share/applications"; fi

if [ ! -e "$plugins" ]; then
    mkdir -p "$plugins"
    cp -r plugins/core "$plugins/"
fi
echo "Installed mps"
[[ :$PATH: = *:$bin:* ]] || echo "$bin isn't in PATH: there, mps is only found by its full path"
